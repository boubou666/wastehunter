use crate::cleanup::{self, Mode};
use crate::danger::Level;
use crate::rules::Category;
use crate::scanner::{self, FileEntry, Finding, Progress, ScanResult};
use crate::updater::{self, UpdateState};
use crate::util::{age_days, fmt_age, fmt_size};
use egui::{Color32, RichText, ThemePreference};
use egui_extras::{Column, TableBuilder};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Waste,
    Map,
    Untouched,
    Large,
}

struct Drive {
    mount: PathBuf,
    label: String,
    total: u64,
    free: u64,
    checked: bool,
}

pub struct App {
    drives: Vec<Drive>,
    folders: Vec<PathBuf>,
    tab: Tab,
    theme: ThemePreference,

    progress: Arc<Progress>,
    scan_rx: Option<Receiver<ScanResult>>,
    result: Option<ScanResult>,

    selected: HashSet<PathBuf>,
    max_danger: u8,
    category_filter: Option<Category>,
    untouched_days: u32,
    min_size_mb: u32,
    sort_col: SortCol,
    sort_asc: bool,
    color_by_danger: bool,

    mode: Mode,
    confirm: bool,
    delete_rx: Option<Receiver<(PathBuf, Result<(), String>)>>,
    delete_pending: usize,
    freed: u64,
    errors: Vec<String>,

    update: updater::Shared,
}

pub fn setup_style(ctx: &egui::Context) {
    use egui::Theme;
    for theme in [Theme::Dark, Theme::Light] {
        let mut v = if theme == Theme::Dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        let accent = if theme == Theme::Dark { Color32::from_rgb(110, 140, 180) } else { Color32::from_rgb(52, 90, 140) };
        v.selection.bg_fill = accent;
        v.selection.stroke.color = Color32::WHITE;
        v.hyperlink_color = accent;
        if theme == Theme::Dark {
            v.panel_fill = Color32::from_rgb(28, 30, 33);
            v.window_fill = Color32::from_rgb(34, 36, 40);
            v.extreme_bg_color = Color32::from_rgb(22, 24, 26);
        } else {
            v.panel_fill = Color32::from_rgb(244, 245, 246);
            v.window_fill = Color32::from_rgb(250, 250, 251);
            v.extreme_bg_color = Color32::WHITE;
        }
        ctx.set_visuals_of(theme, v);
    }
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
    });
}

fn danger_color(level: Level, dark: bool) -> Color32 {
    // Muted, sober palette; level is always also spelled out in text.
    match (level, dark) {
        (Level::Safe, true) => Color32::from_rgb(130, 170, 140),
        (Level::Safe, false) => Color32::from_rgb(50, 110, 70),
        (Level::Low, true) => Color32::from_rgb(150, 175, 130),
        (Level::Low, false) => Color32::from_rgb(90, 120, 40),
        (Level::Medium, true) => Color32::from_rgb(210, 180, 110),
        (Level::Medium, false) => Color32::from_rgb(150, 110, 20),
        (Level::High, true) => Color32::from_rgb(215, 150, 100),
        (Level::High, false) => Color32::from_rgb(170, 80, 20),
        (Level::Critical, true) => Color32::from_rgb(220, 120, 120),
        (Level::Critical, false) => Color32::from_rgb(160, 40, 40),
    }
}

impl App {
    pub fn new(ctx: &egui::Context) -> Self {
        setup_style(ctx);
        let theme = ThemePreference::System;
        ctx.set_theme(theme);

        let disks = sysinfo::Disks::new_with_refreshed_list().ok();
        let list: &[sysinfo::Disk] = disks.as_deref().unwrap_or(&[]);
        let mut drives: Vec<Drive> = list
            .iter()
            .map(|d| Drive {
                mount: d.mount_point().to_path_buf(),
                label: {
                    let n = d.name().to_string_lossy().to_string();
                    if n.is_empty() { d.mount_point().display().to_string() } else { format!("{} ({})", d.mount_point().display(), n) }
                },
                total: d.total_space(),
                free: d.available_space(),
                checked: false,
            })
            .collect();
        drives.sort_by(|a, b| a.mount.cmp(&b.mount));
        drives.dedup_by(|a, b| a.mount == b.mount);

        let update: updater::Shared = Arc::new(Mutex::new(UpdateState::Idle));
        updater::check_async(update.clone(), ctx.clone());

        Self {
            drives,
            folders: Vec::new(),
            tab: Tab::Waste,
            theme,
            progress: Arc::new(Progress::default()),
            scan_rx: None,
            result: None,
            selected: HashSet::new(),
            max_danger: 100,
            category_filter: None,
            untouched_days: 365,
            min_size_mb: 50,
            sort_col: SortCol::Size,
            sort_asc: false,
            color_by_danger: true,
            mode: Mode::Trash,
            confirm: false,
            delete_rx: None,
            delete_pending: 0,
            freed: 0,
            errors: Vec::new(),
            update,
        }
    }

    fn roots(&self) -> Vec<PathBuf> {
        let mut r: Vec<PathBuf> = self.drives.iter().filter(|d| d.checked).map(|d| d.mount.clone()).collect();
        r.extend(self.folders.iter().cloned());
        r
    }

    fn scanning(&self) -> bool {
        self.scan_rx.is_some()
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let roots = self.roots();
        if roots.is_empty() {
            return;
        }
        self.progress = Arc::new(Progress::default());
        self.result = None;
        self.selected.clear();
        self.freed = 0;
        self.errors.clear();
        let (tx, rx) = channel();
        self.scan_rx = Some(rx);
        let progress = self.progress.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let res = scanner::scan(&roots, &progress);
            let _ = tx.send(res);
            ctx.request_repaint();
        });
    }

    fn start_delete(&mut self, ctx: &egui::Context) {
        let paths: Vec<PathBuf> = self.selected.iter().cloned().collect();
        let mode = self.mode;
        let (tx, rx) = channel();
        self.delete_pending = paths.len();
        self.delete_rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for p in paths {
                let r = cleanup::delete(&p, mode);
                let _ = tx.send((p, r));
                ctx.request_repaint();
            }
        });
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.scan_rx {
            if let Ok(res) = rx.try_recv() {
                self.result = Some(res);
                self.scan_rx = None;
            }
        }
        let mut done = false;
        let msgs: Vec<(PathBuf, Result<(), String>)> = match &self.delete_rx {
            Some(rx) => std::iter::from_fn(|| rx.try_recv().ok()).collect(),
            None => Vec::new(),
        };
        {
            for (path, r) in msgs {
                self.delete_pending = self.delete_pending.saturating_sub(1);
                match r {
                    Ok(()) => self.remove_path(&path),
                    Err(e) => self.errors.push(format!("{}: {}", path.display(), e)),
                }
                self.selected.remove(&path);
                if self.delete_pending == 0 {
                    done = true;
                }
            }
        }
        if done {
            self.delete_rx = None;
        }
    }

    fn remove_path(&mut self, path: &Path) {
        if let Some(res) = &mut self.result {
            let freed: u64 = res.findings.iter().filter(|f| f.path.starts_with(path)).map(|f| f.size).sum::<u64>()
                + res.files.iter().filter(|f| f.path.starts_with(path)).map(|f| f.size).sum::<u64>();
            self.freed += freed;
            res.findings.retain(|f| !f.path.starts_with(path));
            res.files.retain(|f| !f.path.starts_with(path));
        }
    }

    fn selected_size(&self) -> u64 {
        let Some(res) = &self.result else { return 0 };
        res.findings.iter().filter(|f| self.selected.contains(&f.path)).map(|f| f.size).sum::<u64>()
            + res.files.iter().filter(|f| self.selected.contains(&f.path)).map(|f| f.size).sum::<u64>()
    }

    fn max_selected_danger(&self) -> u8 {
        let Some(res) = &self.result else { return 0 };
        res.findings.iter().filter(|f| self.selected.contains(&f.path)).map(|f| f.danger)
            .chain(res.files.iter().filter(|f| self.selected.contains(&f.path)).map(|f| f.danger))
            .max().unwrap_or(0)
    }

    // ---- UI pieces -----------------------------------------------------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("WasteHunter");
            ui.weak(format!("v{}", updater::CURRENT));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let before = self.theme;
                egui::ComboBox::from_id_salt("theme")
                    .selected_text(match self.theme {
                        ThemePreference::System => "Theme: System",
                        ThemePreference::Light => "Theme: Light",
                        ThemePreference::Dark => "Theme: Dark",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.theme, ThemePreference::System, "System");
                        ui.selectable_value(&mut self.theme, ThemePreference::Light, "Light");
                        ui.selectable_value(&mut self.theme, ThemePreference::Dark, "Dark");
                    });
                if before != self.theme {
                    ui.ctx().set_theme(self.theme);
                }
                ui.separator();
                self.update_ui(ui);
            });
        });
    }

    fn update_ui(&mut self, ui: &mut egui::Ui) {
        let state = self.update.lock().unwrap().clone();
        match state {
            UpdateState::Idle | UpdateState::UpToDate | UpdateState::Error(_) => {
                let label = match &state {
                    UpdateState::UpToDate => "Up to date. Check again".to_string(),
                    UpdateState::Error(_) => "Update check failed. Retry".to_string(),
                    _ => "Check for updates".to_string(),
                };
                let r = ui.small_button(label);
                if let UpdateState::Error(e) = &state {
                    r.clone().on_hover_text(e);
                }
                if r.clicked() {
                    updater::check_async(self.update.clone(), ui.ctx().clone());
                }
            }
            UpdateState::Checking => {
                ui.spinner();
                ui.weak("Checking for updates");
            }
            UpdateState::Available(v) => {
                if ui.button(format!("Install v{v}")).clicked() {
                    updater::install_async(self.update.clone(), ui.ctx().clone());
                }
                ui.label(RichText::new(format!("Update available: v{v}")).strong());
            }
            UpdateState::Installing => {
                ui.spinner();
                ui.weak("Installing update");
            }
            UpdateState::Installed(v) => {
                ui.label(RichText::new(format!("v{v} installed. Restart to use it.")).strong());
            }
        }
    }

    fn locations_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.label(RichText::new("Locations to analyze").strong());
        ui.add_space(2.0);
        let scanning = self.scanning();
        ui.add_enabled_ui(!scanning, |ui| {
            for d in &mut self.drives {
                ui.checkbox(&mut d.checked, &d.label);
                if d.total > 0 {
                    let used = d.total.saturating_sub(d.free);
                    ui.add(
                        egui::ProgressBar::new(used as f32 / d.total as f32)
                            .desired_height(6.0)
                            .corner_radius(2),
                    );
                    ui.weak(format!("{} free of {}", fmt_size(d.free), fmt_size(d.total)));
                }
                ui.add_space(4.0);
            }
            let mut remove = None;
            for (i, f) in self.folders.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("x").on_hover_text("Remove").clicked() {
                        remove = Some(i);
                    }
                    ui.label(f.display().to_string());
                });
            }
            if let Some(i) = remove {
                self.folders.remove(i);
            }
            if ui.button("Add folder...").clicked() {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    if !self.folders.contains(&p) {
                        self.folders.push(p);
                    }
                }
            }
        });
        ui.add_space(10.0);
        if scanning {
            if ui.button("Cancel scan").clicked() {
                self.progress.cancel.store(true, Ordering::Relaxed);
            }
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "{} files, {}",
                    self.progress.files.load(Ordering::Relaxed),
                    fmt_size(self.progress.bytes.load(Ordering::Relaxed))
                ));
            });
            if let Ok(cur) = self.progress.current.try_lock() {
                ui.add(egui::Label::new(RichText::new(cur.as_str()).small().weak()).truncate());
            }
        } else {
            let enabled = !self.roots().is_empty();
            if ui.add_enabled(enabled, egui::Button::new("Scan")).clicked() {
                let ctx = ui.ctx().clone();
                self.start_scan(&ctx);
            }
            if !enabled {
                ui.weak("Select a disk or add a folder.");
            }
        }
        if let Some(res) = &self.result {
            ui.add_space(10.0);
            ui.separator();
            ui.weak(format!(
                "Scanned {} files ({}) in {:.1?}{}",
                res.total_files,
                fmt_size(res.total_bytes),
                res.elapsed,
                if res.cancelled { ", cancelled" } else { "" }
            ));
            let total: u64 = res.findings.iter().map(|f| f.size).sum();
            ui.label(RichText::new(format!("Reclaimable candidates: {}", fmt_size(total))).strong());
            for cat in Category::ALL {
                let s: u64 = res.findings.iter().filter(|f| f.category == cat).map(|f| f.size).sum();
                if s > 0 {
                    ui.horizontal(|ui| {
                        ui.label(cat.label());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.weak(fmt_size(s)));
                    });
                }
            }
        }
        if self.freed > 0 {
            ui.add_space(6.0);
            ui.label(RichText::new(format!("Freed this session: {}", fmt_size(self.freed))).strong());
        }
    }

    fn overview(&mut self, ui: &mut egui::Ui) {
        let Some(res) = &self.result else { return };
        let total: u64 = res.findings.iter().map(|f| f.size).sum();
        let mut by_group = [0u64; 9];
        for f in &res.findings {
            by_group[group_of(f.category)] += f.size;
        }
        by_group[8] = res.files.iter().map(|f| f.size).sum();
        let sel = self.selected_size();
        let freed = self.freed;
        ui.horizontal(|ui| {
            stat_card(ui, "Reclaimable (waste)", &fmt_size(total), None);
            stat_card(ui, "Selected", &fmt_size(sel), Some(accent(ui.visuals().dark_mode)));
            stat_card(ui, "Freed this session", &fmt_size(freed), None);
            stat_card(ui, "Large files found", &fmt_size(by_group[8]), None);
        });
        ui.add_space(6.0);
        // Stacked bar by category.
        let sum: u64 = by_group.iter().sum();
        if sum > 0 {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 14.0), egui::Sense::hover());
            let mut x = rect.left();
            let mut order: Vec<usize> = (0..9).filter(|&g| by_group[g] > 0).collect();
            order.sort_by_key(|&g| std::cmp::Reverse(by_group[g]));
            for g in &order {
                let w = rect.width() * by_group[*g] as f32 / sum as f32;
                let seg = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2((w - 1.0).max(0.5), rect.height()));
                ui.painter().rect_filled(seg, 2.0, group_color(*g));
                x += w;
            }
            resp.on_hover_ui(|ui| {
                for g in &order {
                    ui.label(format!("{}: {}", group_label(*g), fmt_size(by_group[*g])));
                }
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                for g in &order {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                    ui.painter().rect_filled(r, 2.0, group_color(*g));
                    ui.label(RichText::new(format!("{} {}", group_label(*g), fmt_size(by_group[*g]))).small());
                    ui.add_space(6.0);
                }
            });
        }
        ui.add_space(4.0);
    }

    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Waste, "Waste");
            ui.selectable_value(&mut self.tab, Tab::Map, "Map");
            ui.selectable_value(&mut self.tab, Tab::Untouched, "Untouched files");
            ui.selectable_value(&mut self.tab, Tab::Large, "Large files");
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Max danger");
            ui.add(egui::Slider::new(&mut self.max_danger, 0..=100));
            if matches!(self.tab, Tab::Waste | Tab::Map) {
                egui::ComboBox::from_id_salt("cat")
                    .selected_text(self.category_filter.map(|c| c.label()).unwrap_or("All categories"))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.category_filter, None, "All categories");
                        for c in Category::ALL {
                            ui.selectable_value(&mut self.category_filter, Some(c), c.label());
                        }
                    });
            }
            if self.tab == Tab::Untouched {
                ui.label("Not used for");
                ui.add(egui::Slider::new(&mut self.untouched_days, 30..=1825).suffix(" days"));
            }
            if self.tab != Tab::Waste {
                ui.label("Files over");
                ui.add(egui::Slider::new(&mut self.min_size_mb, 5..=2000).logarithmic(true).suffix(" MB"));
            }
            if self.tab == Tab::Map {
                ui.separator();
                ui.label("Color by");
                ui.selectable_value(&mut self.color_by_danger, true, "Danger");
                ui.selectable_value(&mut self.color_by_danger, false, "Category");
            }
        });
    }

    fn results_table(&mut self, ui: &mut egui::Ui) {
        let Some(res) = &self.result else {
            ui.add_space(40.0);
            ui.vstack_center("Select disks or folders on the left, then press Scan.");
            return;
        };
        let now = SystemTime::now();
        let dark = ui.visuals().dark_mode;
        let mut rows = collect_rows(res, self.tab, self.max_danger, self.category_filter, self.untouched_days, self.min_size_mb, now);

        if rows.is_empty() {
            ui.add_space(20.0);
            ui.weak("Nothing matches the current filters.");
            return;
        }

        if self.tab == Tab::Map {
            let total: u64 = rows.iter().map(|r| r.size).sum();
            ui.weak(format!("{} items, {}. Click a tile to select it; hover for details.", rows.len(), fmt_size(total)));
            if let Some(p) = draw_treemap(ui, &rows, &self.selected, self.color_by_danger, dark) {
                if !self.selected.remove(&p) {
                    self.selected.insert(p);
                }
            }
            return;
        }

        let (mut col, mut asc) = (self.sort_col, self.sort_asc);
        sort_rows(&mut rows, col, asc);
        let total: u64 = rows.iter().map(|r| r.size).sum();
        ui.weak(format!("{} items, {}", rows.len(), fmt_size(total)));

        let mut toggled: Vec<(PathBuf, bool)> = Vec::new();
        let all_selected = rows.iter().all(|r| self.selected.contains(r.path));
        let mut select_all: Option<bool> = None;
        let selected = &self.selected;
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .column(Column::exact(28.0))
            .column(Column::exact(100.0))
            .column(Column::exact(90.0))
            .column(Column::exact(110.0))
            .column(Column::remainder().clip(true))
            .header(24.0, |mut h| {
                h.col(|ui| {
                    let mut on = all_selected;
                    if ui.checkbox(&mut on, "").on_hover_text("Select / deselect all visible").changed() {
                        select_all = Some(on);
                    }
                });
                h.col(|ui| sort_header(ui, "Danger", SortCol::Danger, &mut col, &mut asc));
                h.col(|ui| sort_header(ui, "Size", SortCol::Size, &mut col, &mut asc));
                h.col(|ui| sort_header(ui, "Last used", SortCol::Last, &mut col, &mut asc));
                h.col(|ui| sort_header(ui, "Item", SortCol::Name, &mut col, &mut asc));
            })
            .body(|body| {
                body.rows(40.0, rows.len(), |mut row| {
                    let r = &rows[row.index()];
                    let level = Level::from_score(r.danger);
                    row.col(|ui| {
                        let mut on = selected.contains(r.path);
                        if ui.checkbox(&mut on, "").changed() {
                            toggled.push((r.path.to_path_buf(), on));
                        }
                    });
                    row.col(|ui| {
                        let resp = pill(ui, &format!("{} {}", level.label(), r.danger), danger_color(level, dark));
                        resp.on_hover_ui(|ui| {
                            ui.set_max_width(420.0);
                            ui.strong(format!("Danger {}/100: {}", r.danger, level.label()));
                            for line in r.reasons {
                                ui.label(line);
                            }
                        });
                    });
                    row.col(|ui| { ui.label(RichText::new(fmt_size(r.size)).strong()); });
                    row.col(|ui| { ui.label(fmt_age(age_days(r.last, now))); });
                    row.col(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.horizontal(|ui| {
                                let (sq, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                                ui.painter().rect_filled(sq, 2.0, group_color(r.group));
                                ui.add(egui::Label::new(RichText::new(&r.title).small().weak()).truncate());
                            });
                            ui.add(egui::Label::new(r.path.display().to_string()).truncate())
                                .on_hover_text(r.path.display().to_string());
                        });
                    });
                });
            });
        self.sort_col = col;
        self.sort_asc = asc;
        if let Some(on) = select_all {
            for r in &rows {
                if on { self.selected.insert(r.path.to_path_buf()); } else { self.selected.remove(r.path); }
            }
        }
        for (p, on) in toggled {
            if on { self.selected.insert(p); } else { self.selected.remove(&p); }
        }
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        let n = self.selected.len();
        let size = self.selected_size();
        ui.horizontal(|ui| {
            if ui.button("Select safe items").on_hover_text("Selects every visible item with a Safe score (20 or less)").clicked() {
                if let Some(res) = &self.result {
                    if matches!(self.tab, Tab::Waste | Tab::Map) {
                        for f in res.findings.iter().filter(|f| f.danger <= 20 && self.category_filter.is_none_or(|c| c == f.category)) {
                            self.selected.insert(f.path.clone());
                        }
                    }
                    if self.tab != Tab::Waste {
                        for f in res.files.iter().filter(|f| f.danger <= 20 && f.size >= self.min_size_mb as u64 * 1024 * 1024) {
                            self.selected.insert(f.path.clone());
                        }
                    }
                }
            }
            if ui.button("Clear selection").clicked() {
                self.selected.clear();
            }
            ui.separator();
            ui.selectable_value(&mut self.mode, Mode::Trash, "Move to trash");
            ui.selectable_value(&mut self.mode, Mode::Permanent, "Delete permanently");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let busy = self.delete_rx.is_some();
                if ui.add_enabled(n > 0 && !busy, egui::Button::new(format!("Clean {} items ({})", n, fmt_size(size)))).clicked() {
                    self.confirm = true;
                }
                if busy {
                    ui.spinner();
                    ui.weak(format!("{} remaining", self.delete_pending));
                }
            });
        });
        if self.mode == Mode::Trash {
            ui.weak("Trash is recoverable, but disk space is only released once you empty it.");
        }
        if !self.errors.is_empty() {
            egui::CollapsingHeader::new(RichText::new(format!("{} errors", self.errors.len())).color(Color32::from_rgb(180, 70, 70))).show(ui, |ui| {
                for e in &self.errors {
                    ui.label(e);
                }
            });
        }
    }

    fn confirm_dialog(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut close = false;
        let mut go = false;
        let max = self.max_selected_danger();
        egui::Window::new("Confirm cleanup")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(&ctx, |ui| {
                ui.label(format!("{} items, {} will be {}.", self.selected.len(), fmt_size(self.selected_size()),
                    if self.mode == Mode::Trash { "moved to the trash" } else { "permanently deleted" }));
                if max > 40 {
                    ui.add_space(4.0);
                    ui.colored_label(
                        danger_color(Level::from_score(max), ui.visuals().dark_mode),
                        format!("Your selection includes items with a danger score up to {max}. Review them before continuing."),
                    );
                }
                if self.mode == Mode::Permanent {
                    ui.label("This cannot be undone.");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() { close = true; }
                    if ui.button("Clean").clicked() { go = true; }
                });
            });
        if go {
            self.start_delete(&ctx);
            close = true;
        }
        if close {
            self.confirm = false;
        }
    }
}

trait CenterExt {
    fn vstack_center(&mut self, text: &str);
}
impl CenterExt for egui::Ui {
    fn vstack_center(&mut self, text: &str) {
        self.vertical_centered(|ui| {
            ui.weak(text);
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll();
        if self.scanning() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(4.0);
        });
        egui::Panel::left("locations").default_size(260.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.locations_panel(ui));
        });
        egui::Panel::bottom("actions").show(ui, |ui| {
            ui.add_space(4.0);
            self.bottom_bar(ui);
            ui.add_space(4.0);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            self.overview(ui);
            self.filter_bar(ui);
            self.results_table(ui);
        });
        if self.confirm {
            self.confirm_dialog(ui);
        }
    }
}

// ---- Rows, sorting, colors, treemap -----------------------------------------

#[derive(PartialEq, Clone, Copy)]
enum SortCol {
    Danger,
    Size,
    Last,
    Name,
}

struct Row<'a> {
    path: &'a Path,
    size: u64,
    danger: u8,
    last: Option<SystemTime>,
    title: String,
    group: usize,
    reasons: &'a [String],
}

fn group_of(c: Category) -> usize {
    Category::ALL.iter().position(|x| *x == c).unwrap_or(0)
}

fn group_label(g: usize) -> &'static str {
    Category::ALL.get(g).map(|c| c.label()).unwrap_or("Large files")
}

fn group_color(g: usize) -> Color32 {
    const P: [(u8, u8, u8); 9] = [
        (122, 104, 168), // agent data
        (74, 134, 168),  // dependencies
        (88, 150, 130),  // build output
        (176, 150, 80),  // caches
        (180, 104, 104), // models
        (150, 110, 150), // experiments
        (130, 140, 90),  // temp
        (120, 126, 136), // logs
        (96, 112, 150),  // large files
    ];
    let (r, g2, b) = P[g.min(8)];
    Color32::from_rgb(r, g2, b)
}

fn accent(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(120, 155, 200) } else { Color32::from_rgb(52, 90, 140) }
}

/// Continuous muted green -> amber -> red.
fn danger_gradient(d: u8) -> Color32 {
    let lerp = |a: (u8, u8, u8), b: (u8, u8, u8), t: f32| {
        let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
        (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
    };
    let (g, a, r) = ((72, 138, 96), (196, 158, 70), (188, 78, 78));
    let (x, y, z) = if d <= 50 { lerp(g, a, d as f32 / 50.0) } else { lerp(a, r, (d - 50) as f32 / 50.0) };
    Color32::from_rgb(x, y, z)
}

fn pill(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.5)))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| ui.label(RichText::new(text).color(color).strong().small()))
        .response
}

fn stat_card(ui: &mut egui::Ui, caption: &str, value: &str, color: Option<Color32>) {
    egui::Frame::group(ui.style()).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
        ui.set_min_width(130.0);
        ui.vertical(|ui| {
            let mut t = RichText::new(value).size(20.0).strong();
            if let Some(c) = color {
                t = t.color(c);
            }
            ui.label(t);
            ui.label(RichText::new(caption).small().weak());
        });
    });
}

fn sort_header(ui: &mut egui::Ui, name: &str, me: SortCol, col: &mut SortCol, asc: &mut bool) {
    let active = *col == me;
    let arrow = if !active { "" } else if *asc { " ↑" } else { " ↓" };
    let text = RichText::new(format!("{name}{arrow}")).strong();
    if ui.add(egui::Button::new(text).frame(false)).on_hover_text("Click to sort").clicked() {
        if active {
            *asc = !*asc;
        } else {
            *col = me;
            *asc = matches!(me, SortCol::Name | SortCol::Last); // oldest / A-Z first; big & dangerous first otherwise
        }
    }
}

fn sort_rows(rows: &mut [Row], col: SortCol, asc: bool) {
    match col {
        SortCol::Danger => rows.sort_by_key(|r| r.danger),
        SortCol::Size => rows.sort_by_key(|r| r.size),
        SortCol::Last => rows.sort_by_key(|r| r.last),
        SortCol::Name => rows.sort_by_cached_key(|r| r.path.to_string_lossy().to_lowercase()),
    }
    if !asc {
        rows.reverse();
    }
}

fn collect_rows(
    res: &ScanResult,
    tab: Tab,
    max_danger: u8,
    cat: Option<Category>,
    days: u32,
    min_mb: u32,
    now: SystemTime,
) -> Vec<Row<'_>> {
    let mut rows = Vec::new();
    if matches!(tab, Tab::Waste | Tab::Map) {
        for f in res.findings.iter().filter(|f| f.danger <= max_danger && cat.is_none_or(|c| c == f.category)) {
            rows.push(Row {
                path: &f.path,
                size: f.size,
                danger: f.danger,
                last: f.last_activity,
                title: format!("{}  ·  {}  ·  {} files", f.rule_name, f.category.label(), f.file_count),
                group: group_of(f.category),
                reasons: &f.reasons,
            });
        }
    }
    if tab != Tab::Waste {
        let min = min_mb as u64 * 1024 * 1024;
        for f in res.files.iter().filter(|f| f.size >= min && f.danger <= max_danger) {
            if tab == Tab::Untouched && age_days(f.last_activity, now).is_none_or(|d| d < days as u64) {
                continue;
            }
            // Map shows waste + files, but "Map" with a category filter hides loose files.
            if tab == Tab::Map && cat.is_some() {
                continue;
            }
            rows.push(Row {
                path: &f.path,
                size: f.size,
                danger: f.danger,
                last: f.last_activity,
                title: "Large file".into(),
                group: 8,
                reasons: &f.reasons,
            });
        }
    }
    rows
}

/// Squarified treemap: returns one rect per size (sizes must be sorted descending, > 0).
fn squarify(sizes: &[f64], mut r: egui::Rect) -> Vec<egui::Rect> {
    let n = sizes.len();
    let mut out = vec![egui::Rect::NOTHING; n];
    let total: f64 = sizes.iter().sum();
    if n == 0 || total <= 0.0 || r.width() < 1.0 || r.height() < 1.0 {
        return out;
    }
    let scale = (r.width() as f64 * r.height() as f64) / total;
    let areas: Vec<f64> = sizes.iter().map(|s| s * scale).collect();
    let worst = |row: &[f64], sum: f64, short: f64| {
        let max = row.iter().cloned().fold(f64::MIN, f64::max);
        let min = row.iter().cloned().fold(f64::MAX, f64::min);
        (short * short * max / (sum * sum)).max(sum * sum / (short * short * min))
    };
    let mut i = 0;
    while i < n {
        let short = r.width().min(r.height()) as f64;
        let mut j = i + 1;
        let mut sum = areas[i];
        let mut cur = worst(&areas[i..j], sum, short);
        while j < n {
            let ns = sum + areas[j];
            let w = worst(&areas[i..=j], ns, short);
            if w > cur {
                break;
            }
            sum = ns;
            cur = w;
            j += 1;
        }
        let thick = (sum / short) as f32;
        if r.width() >= r.height() {
            let mut y = r.top();
            for k in i..j {
                let h = (areas[k] / sum * short) as f32;
                out[k] = egui::Rect::from_min_size(egui::pos2(r.left(), y), egui::vec2(thick, h));
                y += h;
            }
            r.min.x += thick;
        } else {
            let mut x = r.left();
            for k in i..j {
                let w = (areas[k] / sum * short) as f32;
                out[k] = egui::Rect::from_min_size(egui::pos2(x, r.top()), egui::vec2(w, thick));
                x += w;
            }
            r.min.y += thick;
        }
        i = j;
    }
    out
}

/// Draws the treemap; returns the path of a clicked tile.
fn draw_treemap(
    ui: &mut egui::Ui,
    rows: &[Row],
    selected: &HashSet<PathBuf>,
    by_danger: bool,
    dark: bool,
) -> Option<PathBuf> {
    let (resp, painter) = ui.allocate_painter(ui.available_size(), egui::Sense::click());
    let area = resp.rect;
    painter.rect_filled(area, 3.0, ui.visuals().extreme_bg_color);

    let mut groups: Vec<(usize, Vec<usize>, f64)> = Vec::new();
    for g in 0..9 {
        let idx: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].group == g && rows[i].size > 0).collect();
        if !idx.is_empty() {
            let t = idx.iter().map(|&i| rows[i].size as f64).sum();
            groups.push((g, idx, t));
        }
    }
    groups.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap());
    let sizes: Vec<f64> = groups.iter().map(|g| g.2).collect();
    let grects = squarify(&sizes, area.shrink(2.0));

    let pointer = resp.hover_pos();
    let mut hovered: Option<usize> = None;
    let text_on = Color32::from_rgb(245, 245, 245);
    let font = egui::FontId::proportional(11.0);

    for ((g, idx, _), grect) in groups.iter().zip(grects) {
        let grect = grect.shrink(1.5);
        if grect.width() < 4.0 || grect.height() < 4.0 {
            continue;
        }
        let header_h = if grect.height() > 46.0 && grect.width() > 70.0 { 16.0 } else { 0.0 };
        if header_h > 0.0 {
            painter.with_clip_rect(grect).text(
                grect.left_top() + egui::vec2(3.0, 1.0),
                egui::Align2::LEFT_TOP,
                group_label(*g),
                egui::FontId::proportional(11.0),
                group_color(*g).gamma_multiply(if dark { 1.5 } else { 1.0 }),
            );
        }
        let inner = egui::Rect::from_min_max(grect.left_top() + egui::vec2(0.0, header_h), grect.right_bottom());
        let mut order = idx.clone();
        order.sort_by_key(|&i| std::cmp::Reverse(rows[i].size));
        let sz: Vec<f64> = order.iter().map(|&i| rows[i].size as f64).collect();
        for (&i, tile) in order.iter().zip(squarify(&sz, inner)) {
            let tile = tile.shrink(1.0);
            if tile.width() < 2.0 || tile.height() < 2.0 {
                continue;
            }
            let r = &rows[i];
            let base = if by_danger { danger_gradient(r.danger) } else { group_color(r.group) };
            let is_hover = pointer.is_some_and(|p| tile.contains(p));
            if is_hover {
                hovered = Some(i);
            }
            let fill = if is_hover { base.gamma_multiply(1.0) } else { base.gamma_multiply(0.82) };
            painter.rect_filled(tile, 2.0, fill);
            if selected.contains(r.path) {
                painter.rect_stroke(tile, 2.0, egui::Stroke::new(2.5, Color32::WHITE), egui::StrokeKind::Inside);
                painter.rect_stroke(tile.shrink(2.5), 1.0, egui::Stroke::new(1.0, Color32::from_black_alpha(160)), egui::StrokeKind::Inside);
            } else if is_hover {
                painter.rect_stroke(tile, 2.0, egui::Stroke::new(1.5, text_on), egui::StrokeKind::Inside);
            }
            if tile.width() > 60.0 && tile.height() > 30.0 {
                let name = {
                    let leaf = r.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    match r.path.parent().and_then(|p| p.file_name()) {
                        Some(par) => format!("{}\\{}", par.to_string_lossy(), leaf),
                        None => leaf,
                    }
                };
                let p = painter.with_clip_rect(tile.shrink(1.0));
                p.text(tile.left_top() + egui::vec2(5.0, 3.0), egui::Align2::LEFT_TOP, name, font.clone(), text_on);
                p.text(tile.left_top() + egui::vec2(5.0, 17.0), egui::Align2::LEFT_TOP, fmt_size(r.size), font.clone(), text_on.gamma_multiply(0.8));
            }
        }
    }

    let mut clicked = None;
    if let Some(i) = hovered {
        let r = &rows[i];
        if resp.clicked() {
            clicked = Some(r.path.to_path_buf());
        }
        let level = Level::from_score(r.danger);
        resp.on_hover_ui_at_pointer(|ui| {
            ui.set_max_width(420.0);
            ui.strong(r.path.display().to_string());
            ui.label(&r.title);
            ui.label(format!("{}  ·  last used {}", fmt_size(r.size), fmt_age(age_days(r.last, SystemTime::now()))));
            ui.colored_label(danger_color(level, ui.visuals().dark_mode), format!("Danger {} ({})", r.danger, level.label()));
            ui.weak("Click to select / deselect");
        });
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squarify_fills_area_without_overlap() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 300.0));
        let sizes = [50.0, 30.0, 10.0, 6.0, 4.0];
        let rects = squarify(&sizes, area);
        let total: f32 = rects.iter().map(|r| r.width() * r.height()).sum();
        assert!((total - 120_000.0).abs() < 50.0, "{total}");
        for r in &rects {
            assert!(area.expand(0.5).contains_rect(*r));
        }
    }
}
