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

    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Waste, "Waste");
            ui.selectable_value(&mut self.tab, Tab::Untouched, "Untouched files");
            ui.selectable_value(&mut self.tab, Tab::Large, "Large files");
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Max danger");
            ui.add(egui::Slider::new(&mut self.max_danger, 0..=100));
            match self.tab {
                Tab::Waste => {
                    egui::ComboBox::from_id_salt("cat")
                        .selected_text(self.category_filter.map(|c| c.label()).unwrap_or("All categories"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.category_filter, None, "All categories");
                            for c in Category::ALL {
                                ui.selectable_value(&mut self.category_filter, Some(c), c.label());
                            }
                        });
                }
                Tab::Untouched => {
                    ui.label("Not used for");
                    ui.add(egui::Slider::new(&mut self.untouched_days, 30..=1825).suffix(" days"));
                    ui.label("Min size");
                    ui.add(egui::Slider::new(&mut self.min_size_mb, 5..=2000).logarithmic(true).suffix(" MB"));
                }
                Tab::Large => {
                    ui.label("Min size");
                    ui.add(egui::Slider::new(&mut self.min_size_mb, 5..=2000).logarithmic(true).suffix(" MB"));
                }
            }
        });
    }

    fn results_table(&mut self, ui: &mut egui::Ui) {
        let Some(res) = &self.result else {
            ui.add_space(30.0);
            ui.vstack_center("Select disks or folders on the left, then press Scan.");
            return;
        };
        let now = SystemTime::now();
        let dark = ui.visuals().dark_mode;

        struct Row<'a> {
            path: &'a Path,
            size: u64,
            danger: u8,
            last: Option<SystemTime>,
            title: String,
            reasons: &'a [String],
        }
        let mut rows: Vec<Row> = Vec::new();
        match self.tab {
            Tab::Waste => {
                for f in res.findings.iter().filter(|f| f.danger <= self.max_danger && self.category_filter.is_none_or(|c| c == f.category)) {
                    rows.push(finding_row(f));
                }
            }
            Tab::Untouched | Tab::Large => {
                let min = self.min_size_mb as u64 * 1024 * 1024;
                for f in res.files.iter().filter(|f| f.size >= min && f.danger <= self.max_danger) {
                    if self.tab == Tab::Untouched && age_days(f.last_activity, now).is_none_or(|d| d < self.untouched_days as u64) {
                        continue;
                    }
                    rows.push(file_row(f));
                }
                if self.tab == Tab::Untouched {
                    rows.sort_by_key(|r| r.last);
                }
            }
        }

        fn finding_row(f: &Finding) -> Row<'_> {
            Row { path: &f.path, size: f.size, danger: f.danger, last: f.last_activity,
                  title: format!("{}  ·  {}  ·  {} files", f.rule_name, f.category.label(), f.file_count), reasons: &f.reasons }
        }
        fn file_row(f: &FileEntry) -> Row<'_> {
            Row { path: &f.path, size: f.size, danger: f.danger, last: f.last_activity, title: "File".into(), reasons: &f.reasons }
        }

        if rows.is_empty() {
            ui.add_space(20.0);
            ui.weak("Nothing matches the current filters.");
            return;
        }
        let total: u64 = rows.iter().map(|r| r.size).sum();
        ui.weak(format!("{} items, {}", rows.len(), fmt_size(total)));

        let mut toggled: Vec<(PathBuf, bool)> = Vec::new();
        let selected = &self.selected;
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .column(Column::exact(28.0))
            .column(Column::exact(90.0))
            .column(Column::exact(80.0))
            .column(Column::exact(100.0))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut h| {
                h.col(|_| {});
                h.col(|ui| { ui.strong("Danger"); });
                h.col(|ui| { ui.strong("Size"); });
                h.col(|ui| { ui.strong("Last used"); });
                h.col(|ui| { ui.strong("Item"); });
            })
            .body(|body| {
                body.rows(38.0, rows.len(), |mut row| {
                    let r = &rows[row.index()];
                    let level = Level::from_score(r.danger);
                    row.col(|ui| {
                        let mut on = selected.contains(r.path);
                        if ui.checkbox(&mut on, "").changed() {
                            toggled.push((r.path.to_path_buf(), on));
                        }
                    });
                    row.col(|ui| {
                        let resp = ui.label(RichText::new(format!("{} {}", level.label(), r.danger)).color(danger_color(level, dark)).strong());
                        resp.on_hover_ui(|ui| {
                            ui.set_max_width(420.0);
                            ui.strong(format!("Danger {}/100: {}", r.danger, level.label()));
                            for line in r.reasons {
                                ui.label(line);
                            }
                        });
                    });
                    row.col(|ui| { ui.label(fmt_size(r.size)); });
                    row.col(|ui| { ui.label(fmt_age(age_days(r.last, now))); });
                    row.col(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add(egui::Label::new(RichText::new(&r.title).small().weak()).truncate());
                            ui.add(egui::Label::new(r.path.display().to_string()).truncate())
                                .on_hover_text(r.path.display().to_string());
                        });
                    });
                });
            });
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
                    if self.tab == Tab::Waste {
                        for f in res.findings.iter().filter(|f| f.danger <= 20 && self.category_filter.is_none_or(|c| c == f.category)) {
                            self.selected.insert(f.path.clone());
                        }
                    } else {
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
            self.filter_bar(ui);
            self.results_table(ui);
        });
        if self.confirm {
            self.confirm_dialog(ui);
        }
    }
}
