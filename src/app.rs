use crate::cleanup::{self, Mode};
use crate::danger::Level;
use crate::history::{self, ChangeRow};
use crate::rules::Category;
use crate::scanner::{self, FileEntry, Finding, Kind, Node, Progress, ScanResult};
use crate::updater::{self, UpdateState};
use crate::util::{age_days, fmt_age, fmt_size};
use egui::{Color32, RichText, ThemePreference};
use egui_extras::{Column, TableBuilder};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Waste,
    Map,
    Disk,
    Growth,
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
    sort_keys: Vec<(SortCol, bool)>,
    ctx_target: Option<CtxTarget>,
    extra: HashMap<PathBuf, (u64, u8)>,
    nav: Vec<usize>,
    disk_color: DiskColor,
    snapshots: Vec<history::SnapInfo>,
    baseline: Option<usize>,
    changes: Vec<ChangeRow>,
    changes_dirty: bool,
    base_ts: u64,
    growth_mode: GrowthMode,
    recent_hours: u32,
    recent_rows: Option<(u32, Vec<ChangeRow>)>,
    min_change_mb: u32,
    deepest_only: bool,
    kind_filter: KindFilter,
    dir_filter: DirFilter,
    change_sort: Vec<(ChangeCol, bool)>,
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
            sort_keys: vec![(SortCol::Size, false)],
            ctx_target: None,
            extra: HashMap::new(),
            nav: Vec::new(),
            disk_color: DiskColor::Type,
            snapshots: Vec::new(),
            baseline: None,
            changes: Vec::new(),
            changes_dirty: false,
            base_ts: 0,
            growth_mode: GrowthMode::Since,
            recent_hours: 24,
            recent_rows: None,
            min_change_mb: 50,
            deepest_only: true,
            kind_filter: KindFilter::All,
            dir_filter: DirFilter::Grew,
            change_sort: vec![(ChangeCol::Change, false)],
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
        self.extra.clear();
        self.nav.clear();
        self.freed = 0;
        self.errors.clear();
        let (tx, rx) = channel();
        self.scan_rx = Some(rx);
        let progress = self.progress.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut res = scanner::scan(&roots, &progress);
            if !res.cancelled {
                let ts = history::now_secs();
                if history::save(&res.tree, &scanner::dedupe_roots(&roots), ts).is_ok() {
                    res.snapshot_ts = ts;
                }
            }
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
        let mut scan_done = false;
        if let Some(rx) = &self.scan_rx {
            if let Ok(res) = rx.try_recv() {
                self.result = Some(res);
                scan_done = true;
            }
        }
        if scan_done {
            self.scan_rx = None;
            self.after_scan();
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
                self.extra.remove(&path);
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
            remove_from_tree(&mut res.tree, path);
            self.changes_dirty = true;
            self.recent_rows = None;
        }
    }

    fn selected_size(&self) -> u64 {
        let Some(res) = &self.result else { return 0 };
        res.findings.iter().filter(|f| self.selected.contains(&f.path)).map(|f| f.size).sum::<u64>()
            + res.files.iter().filter(|f| self.selected.contains(&f.path)).map(|f| f.size).sum::<u64>()
            + self.extra.iter().filter(|(p, _)| self.selected.contains(*p)).map(|(_, v)| v.0).sum::<u64>()
    }

    fn max_selected_danger(&self) -> u8 {
        let Some(res) = &self.result else { return 0 };
        res.findings.iter().filter(|f| self.selected.contains(&f.path)).map(|f| f.danger)
            .chain(res.files.iter().filter(|f| self.selected.contains(&f.path)).map(|f| f.danger))
            .chain(self.extra.iter().filter(|(p, _)| self.selected.contains(*p)).map(|(_, v)| v.1))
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
            ui.selectable_value(&mut self.tab, Tab::Map, "Waste map");
            ui.selectable_value(&mut self.tab, Tab::Disk, "Disk map");
            ui.selectable_value(&mut self.tab, Tab::Growth, "Growth");
            ui.selectable_value(&mut self.tab, Tab::Untouched, "Untouched files");
            ui.selectable_value(&mut self.tab, Tab::Large, "Large files");
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if self.tab == Tab::Growth {
                return;
            }
            if self.tab == Tab::Disk {
                ui.label("Color by");
                ui.selectable_value(&mut self.disk_color, DiskColor::Type, "File type");
                ui.selectable_value(&mut self.disk_color, DiskColor::Age, "Age");
                ui.separator();
                ui.weak("Click: zoom into the folder under the cursor. Ctrl+click: select a file. Right-click: menu.");
                return;
            }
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

    fn disk_view(&mut self, ui: &mut egui::Ui) {
        let Some(res) = &self.result else { return };
        if res.tree.is_empty() {
            ui.weak("No data.");
            return;
        }
        if self.nav.is_empty() && res.tree.len() == 1 {
            self.nav.push(0);
        }
        // Resolve the current folder; fall back to the top if the path became invalid.
        let resolved = resolve_nav(&res.tree, &self.nav);
        if resolved.is_none() {
            self.nav.clear();
        }
        let (children, other, other_cls, base): (&[Node], u64, u8, PathBuf) = match resolve_nav(&res.tree, &self.nav) {
            Some((n, p)) => (&n.children[..], n.other, residual_class(n), p),
            None => (&res.tree[..], 0, 0, PathBuf::new()),
        };
        let dark = ui.visuals().dark_mode;

        // Breadcrumbs.
        let mut go_to: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            if ui.small_button("All disks").clicked() {
                go_to = Some(0);
            }
            let mut node_list: &[Node] = &res.tree;
            for (depth, &i) in self.nav.iter().enumerate() {
                let Some(n) = node_list.get(i) else { break };
                ui.weak(">");
                if ui.small_button(&n.name).clicked() {
                    go_to = Some(depth + 1);
                }
                node_list = &n.children;
            }
            ui.separator();
            let total: u64 = children.iter().map(|c| c.size).sum::<u64>() + other;
            ui.weak(format!("{} in this folder", fmt_size(total)));
        });
        // Legend.
        ui.horizontal_wrapped(|ui| match self.disk_color {
            DiskColor::Type => {
                for (i, n) in crate::util::CLASS_NAMES.iter().enumerate() {
                    swatch(ui, class_color(i as u8), n);
                }
            }
            DiskColor::Age => {
                for (label, d) in [("< 1 month", 10u64), ("< 6 months", 90), ("< 1 year", 270), ("< 2 years", 540), ("older", 900)] {
                    swatch(ui, age_color(Some(d)), label);
                }
            }
        });
        ui.add_space(2.0);

        let now = SystemTime::now();
        let ev = draw_disk_map(ui, children, other, other_cls, &base, &self.selected, self.disk_color, dark, now, &mut self.ctx_target, !self.nav.is_empty());
        if let Some(depth) = go_to {
            if depth == 0 {
                self.nav.clear();
            } else {
                self.nav.truncate(depth);
            }
        }
        match ev {
            Some(MapEvent::Drill(rel)) => self.nav.extend(rel),
            Some(MapEvent::Up) => {
                self.nav.pop();
                if self.nav.len() == 1 && res.tree.len() == 1 {
                    self.nav.clear();
                    self.nav.push(0);
                }
            }
            Some(MapEvent::Toggle(p, s, d)) => toggle_sel(&mut self.selected, &mut self.extra, res, p, s, d),
            None => {}
        }
    }

    fn results_table(&mut self, ui: &mut egui::Ui) {
        let Some(res) = &self.result else {
            ui.add_space(40.0);
            ui.vstack_center("Select disks or folders on the left, then press Scan.");
            return;
        };
        if self.tab == Tab::Disk {
            self.disk_view(ui);
            return;
        }
        if self.tab == Tab::Growth {
            self.growth_view(ui);
            return;
        }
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
            ui.weak(format!("{} items, {}. Click a tile to select it; right-click for more; hover for details.", rows.len(), fmt_size(total)));
            if let Some(MapEvent::Toggle(p, s, d)) = draw_treemap(ui, &rows, &self.selected, self.color_by_danger, dark, &mut self.ctx_target) {
                toggle_sel(&mut self.selected, &mut self.extra, res, p, s, d);
            }
            return;
        }

        let mut keys = self.sort_keys.clone();
        sort_rows(&mut rows, &keys);
        let total: u64 = rows.iter().map(|r| r.size).sum();
        ui.horizontal(|ui| {
            ui.weak(format!("{} items, {}", rows.len(), fmt_size(total)));
            ui.weak("  |  Sort: click a header. Shift+click adds a secondary sort, Ctrl+click removes one.");
        });

        let mut toggled: Vec<(PathBuf, bool)> = Vec::new();
        let all_selected = rows.iter().all(|r| self.selected.contains(r.path));
        let mut select_all: Option<bool> = None;
        let selected = &self.selected;
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .column(Column::exact(28.0))
            .column(Column::exact(110.0))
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
                h.col(|ui| sort_header(ui, "Danger", SortCol::Danger, &mut keys, true));
                h.col(|ui| sort_header(ui, "Size", SortCol::Size, &mut keys, false));
                h.col(|ui| sort_header(ui, "Last used", SortCol::Last, &mut keys, true));
                h.col(|ui| sort_header(ui, "Item", SortCol::Name, &mut keys, true));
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
                            let resp = ui.add(egui::Label::new(r.path.display().to_string()).truncate().sense(egui::Sense::click()));
                            resp.clone().on_hover_text(r.path.display().to_string());
                            resp.context_menu(|ui| {
                                if ui.button("Open in file explorer").clicked() {
                                    crate::util::reveal_in_file_manager(r.path);
                                    ui.close();
                                }
                                if ui.button("Copy path").clicked() {
                                    ui.ctx().copy_text(r.path.display().to_string());
                                    ui.close();
                                }
                            });
                        });
                    });
                });
            });
        self.sort_keys = keys;
        if let Some(on) = select_all {
            for r in &rows {
                if on { self.selected.insert(r.path.to_path_buf()); } else { self.selected.remove(r.path); }
            }
        }
        for (p, on) in toggled {
            if on { self.selected.insert(p); } else { self.selected.remove(&p); }
        }
    }

    // ---- Growth ---------------------------------------------------------

    fn after_scan(&mut self) {
        let cur_ts = self.result.as_ref().map_or(0, |r| r.snapshot_ts);
        self.snapshots = history::list().into_iter().filter(|s| s.ts != cur_ts).collect();
        let cur_roots: Vec<PathBuf> = self
            .result
            .as_ref()
            .map(|r| r.tree.iter().map(|n| PathBuf::from(&n.name)).collect())
            .unwrap_or_default();
        self.baseline = self
            .snapshots
            .iter()
            .position(|s| s.roots.iter().any(|r| cur_roots.iter().any(|c| r.starts_with(c) || c.starts_with(r))));
        self.changes_dirty = true;
        self.recent_rows = None;
    }

    fn recompute_changes(&mut self) {
        self.changes_dirty = false;
        self.changes.clear();
        let (Some(res), Some(bi)) = (&self.result, self.baseline) else { return };
        let Some(info) = self.snapshots.get(bi) else { return };
        let base = history::load(info);
        let cur = history::flatten(&res.tree, history::SNAP_MIN);
        let cur_roots: Vec<PathBuf> = res.tree.iter().map(|n| PathBuf::from(&n.name)).collect();
        self.changes = history::diff(&cur, &base, &cur_roots, &info.roots);
        self.base_ts = info.ts;
    }

    fn growth_view(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.growth_mode, GrowthMode::Since, "Since an earlier scan");
            ui.selectable_value(&mut self.growth_mode, GrowthMode::Recent, "Recently modified");
        });
        ui.add_space(2.0);
        match self.growth_mode {
            GrowthMode::Since => self.growth_since(ui),
            GrowthMode::Recent => self.growth_recent(ui),
        }
    }

    fn change_filters(&mut self, ui: &mut egui::Ui, since: bool) {
        ui.horizontal_wrapped(|ui| {
            if since {
                let before = self.dir_filter;
                egui::ComboBox::from_id_salt("dirf")
                    .selected_text(match self.dir_filter {
                        DirFilter::Grew => "Growth only",
                        DirFilter::Shrank => "Shrinkage only",
                        DirFilter::Both => "Growth and shrinkage",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.dir_filter, DirFilter::Grew, "Growth only");
                        ui.selectable_value(&mut self.dir_filter, DirFilter::Shrank, "Shrinkage only");
                        ui.selectable_value(&mut self.dir_filter, DirFilter::Both, "Growth and shrinkage");
                    });
                if before != self.dir_filter {
                    self.change_sort = vec![(ChangeCol::Change, self.dir_filter == DirFilter::Shrank)];
                }
            }
            egui::ComboBox::from_id_salt("kindf")
                .selected_text(match self.kind_filter {
                    KindFilter::All => "Files and folders",
                    KindFilter::Folders => "Folders only",
                    KindFilter::Files => "Files only",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.kind_filter, KindFilter::All, "Files and folders");
                    ui.selectable_value(&mut self.kind_filter, KindFilter::Folders, "Folders only");
                    ui.selectable_value(&mut self.kind_filter, KindFilter::Files, "Files only");
                });
            ui.label("At least");
            ui.add(egui::Slider::new(&mut self.min_change_mb, 1..=5000).logarithmic(true).suffix(" MB"));
            ui.checkbox(&mut self.deepest_only, "Deepest items only")
                .on_hover_text("Hide a folder when a single item inside it explains most of its change");
        });
    }

    fn growth_since(&mut self, ui: &mut egui::Ui) {
        let now_s = history::now_secs();
        if self.snapshots.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No earlier scan to compare with yet").strong());
                ui.weak("Every completed scan is saved. Scan again in a few hours or days and the growth shows up here.");
                ui.weak("Meanwhile, \"Recently modified\" works from this scan alone.");
            });
            return;
        }
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.label("Compare with");
            let label = self
                .baseline
                .and_then(|i| self.snapshots.get(i))
                .map(|s| snap_label(s, now_s))
                .unwrap_or_else(|| "pick a scan".into());
            egui::ComboBox::from_id_salt("baseline").selected_text(label).width(260.0).show_ui(ui, |ui| {
                for (i, s) in self.snapshots.iter().enumerate() {
                    if ui.selectable_label(self.baseline == Some(i), snap_label(s, now_s)).clicked() {
                        self.baseline = Some(i);
                        changed = true;
                    }
                }
            });
            ui.weak("closest to:");
            for (label, secs) in [("1 hour", 3_600u64), ("6 hours", 21_600), ("1 day", 86_400), ("1 week", 604_800)] {
                if ui.small_button(label).clicked() {
                    let target = now_s.saturating_sub(secs);
                    self.baseline = self
                        .snapshots
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, s)| s.ts.abs_diff(target))
                        .map(|(i, _)| i);
                    changed = true;
                }
            }
        });
        if changed {
            self.changes_dirty = true;
        }
        if self.changes_dirty {
            self.recompute_changes();
        }
        self.change_filters(ui, true);
        let Some(res) = &self.result else { return };
        let min = self.min_change_mb as i64 * 1024 * 1024;
        let rows: Vec<&ChangeRow> = self
            .changes
            .iter()
            .filter(|r| {
                r.change.abs() >= min
                    && match self.dir_filter {
                        DirFilter::Grew => r.change > 0,
                        DirFilter::Shrank => r.change < 0,
                        DirFilter::Both => true,
                    }
                    && match self.kind_filter {
                        KindFilter::All => true,
                        KindFilter::Folders => r.is_dir,
                        KindFilter::Files => !r.is_dir,
                    }
                    && !(self.deepest_only && r.explained)
            })
            .collect();
        let elapsed_days = now_s.saturating_sub(self.base_ts).max(60) as f64 / 86_400.0;
        let net: i64 = rows.iter().filter(|r| !r.is_dir).map(|r| r.change).sum();
        ui.weak(format!(
            "{} items. Changes over {} ({} net across the files listed).",
            rows.len(),
            fmt_ago(now_s.saturating_sub(self.base_ts)).replace(" ago", ""),
            fmt_delta(net)
        ));
        change_table(ui, &rows, true, &mut self.change_sort, &mut self.selected, &mut self.extra, res, elapsed_days);
    }

    fn growth_recent(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Modified in the last");
            egui::ComboBox::from_id_salt("recentwin")
                .selected_text(window_label(self.recent_hours))
                .show_ui(ui, |ui| {
                    for h in [1u32, 6, 24, 72, 168, 720] {
                        ui.selectable_value(&mut self.recent_hours, h, window_label(h));
                    }
                });
            ui.weak("Files over 1 MB; folders show how much recently modified data they hold.");
        });
        self.change_filters(ui, false);
        let Some(res) = &self.result else { return };
        let hours = self.recent_hours;
        if self.recent_rows.as_ref().is_none_or(|(h, _)| *h != hours) {
            let cutoff = SystemTime::now() - std::time::Duration::from_secs(hours as u64 * 3600);
            self.recent_rows = Some((hours, history::recent(&res.tree, cutoff)));
        }
        let min = self.min_change_mb as i64 * 1024 * 1024;
        let all = &self.recent_rows.as_ref().unwrap().1;
        let rows: Vec<&ChangeRow> = all
            .iter()
            .filter(|r| {
                r.change >= min
                    && match self.kind_filter {
                        KindFilter::All => true,
                        KindFilter::Folders => r.is_dir,
                        KindFilter::Files => !r.is_dir,
                    }
                    && !(self.deepest_only && r.explained)
            })
            .collect();
        ui.weak(format!("{} items", rows.len()));
        change_table(ui, &rows, false, &mut self.change_sort, &mut self.selected, &mut self.extra, res, 1.0);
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
                self.extra.clear();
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

fn sort_header<T: PartialEq + Copy>(ui: &mut egui::Ui, name: &str, me: T, keys: &mut Vec<(T, bool)>, default_asc: bool) {
    let pos = keys.iter().position(|k| k.0 == me);
    let mut label = name.to_string();
    if let Some(p) = pos {
        label.push_str(if keys[p].1 { " ↑" } else { " ↓" });
        if keys.len() > 1 {
            label.push_str(&format!(" {}", p + 1));
        }
    }
    let resp = ui
        .add(egui::Button::new(RichText::new(label).strong()).frame(false))
        .on_hover_text("Click: sort by this column\nShift+click: add as secondary sort\nCtrl+click: remove from sort");
    if resp.clicked() {
        let (shift, ctrl) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
        if ctrl {
            if keys.len() > 1 {
                keys.retain(|k| k.0 != me);
            }
        } else if shift {
            match pos {
                Some(p) => keys[p].1 = !keys[p].1,
                None => keys.push((me, default_asc)),
            }
        } else {
            match pos {
                Some(0) => keys[0].1 = !keys[0].1,
                _ => *keys = vec![(me, default_asc)],
            }
        }
    }
}

fn sort_rows(rows: &mut [Row], keys: &[(SortCol, bool)]) {
    rows.sort_by(|a, b| {
        for (col, asc) in keys {
            let o = match col {
                SortCol::Danger => a.danger.cmp(&b.danger),
                SortCol::Size => a.size.cmp(&b.size),
                SortCol::Last => a.last.cmp(&b.last),
                SortCol::Name => a.path.cmp(b.path),
            };
            let o = if *asc { o } else { o.reverse() };
            if o != std::cmp::Ordering::Equal {
                return o;
            }
        }
        std::cmp::Ordering::Equal
    });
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

/// Draws the treemap of reclaimable items.
fn draw_treemap(
    ui: &mut egui::Ui,
    rows: &[Row],
    selected: &HashSet<PathBuf>,
    by_danger: bool,
    dark: bool,
    ctx_target: &mut Option<CtxTarget>,
) -> Option<MapEvent> {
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
            let fill = if is_hover { base } else { base.gamma_multiply(0.82) };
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

    let mut event = None;
    if resp.secondary_clicked() {
        *ctx_target = hovered.map(|i| CtxTarget { path: rows[i].path.to_path_buf(), size: rows[i].size, danger: rows[i].danger, zoom: Vec::new() });
    }
    if let Some(i) = hovered {
        let r = &rows[i];
        if resp.clicked() {
            event = Some(MapEvent::Toggle(r.path.to_path_buf(), r.size, r.danger));
        }
        let level = Level::from_score(r.danger);
        resp.clone().on_hover_ui_at_pointer(|ui| {
            ui.set_max_width(420.0);
            ui.strong(r.path.display().to_string());
            ui.label(&r.title);
            ui.label(format!("{}  ·  last used {}", fmt_size(r.size), fmt_age(age_days(r.last, SystemTime::now()))));
            ui.colored_label(danger_color(level, ui.visuals().dark_mode), format!("Danger {} ({})", r.danger, level.label()));
            ui.weak("Click to select / deselect. Right-click for more.");
        });
    }
    if let Some(e) = map_context_menu(&resp, ctx_target, selected, false) {
        event = Some(e);
    }
    event
}

// ---- Full-disk treemap ----------------------------------------------------

#[derive(PartialEq, Clone, Copy)]
enum DiskColor {
    Type,
    Age,
}

/// What a right-click landed on.
#[derive(Clone)]
struct CtxTarget {
    path: PathBuf,
    size: u64,
    danger: u8,
    /// Folders above the target that can be zoomed into: (name, relative index path).
    zoom: Vec<(String, Vec<usize>)>,
}

enum MapEvent {
    Toggle(PathBuf, u64, u8),
    Drill(Vec<usize>),
    Up,
}

fn toggle_sel(
    sel: &mut HashSet<PathBuf>,
    extra: &mut HashMap<PathBuf, (u64, u8)>,
    res: &ScanResult,
    path: PathBuf,
    size: u64,
    danger: u8,
) {
    if sel.remove(&path) {
        extra.remove(&path);
        return;
    }
    let known = res.findings.iter().any(|f| f.path == path) || res.files.iter().any(|f| f.path == path);
    if !known {
        extra.insert(path.clone(), (size, danger));
    }
    sel.insert(path);
}

fn map_context_menu(
    resp: &egui::Response,
    target: &Option<CtxTarget>,
    selected: &HashSet<PathBuf>,
    can_up: bool,
) -> Option<MapEvent> {
    let mut ev = None;
    resp.context_menu(|ui| match target {
        None => {
            ui.weak("Nothing here");
            if can_up && ui.button("Go up one level").clicked() {
                ev = Some(MapEvent::Up);
                ui.close();
            }
        }
        Some(t) => {
            let name = t.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| t.path.display().to_string());
            ui.label(RichText::new(name).strong());
            ui.weak(fmt_size(t.size));
            ui.separator();
            if ui.button("Open in file explorer").clicked() {
                crate::util::reveal_in_file_manager(&t.path);
                ui.close();
            }
            if ui.button("Copy path").clicked() {
                ui.ctx().copy_text(t.path.display().to_string());
                ui.close();
            }
            let sel = selected.contains(&t.path);
            if ui.button(if sel { "Deselect for cleanup" } else { "Select for cleanup" }).clicked() {
                ev = Some(MapEvent::Toggle(t.path.clone(), t.size, t.danger));
                ui.close();
            }
            for (name, rel) in t.zoom.iter().take(8) {
                if ui.button(format!("Zoom into {name}")).clicked() {
                    ev = Some(MapEvent::Drill(rel.clone()));
                    ui.close();
                }
            }
            if can_up && ui.button("Go up one level").clicked() {
                ev = Some(MapEvent::Up);
                ui.close();
            }
        }
    });
    ev
}

fn class_color(c: u8) -> Color32 {
    const P: [(u8, u8, u8); 9] = [
        (140, 144, 152), // other
        (222, 72, 72),   // video
        (238, 144, 48),  // audio
        (66, 184, 112),  // images
        (176, 84, 214),  // archives
        (64, 112, 232),  // programs
        (232, 204, 52),  // code & docs
        (40, 188, 204),  // data & models
        (232, 70, 160),  // disk images
    ];
    let (r, g, b) = P[(c as usize).min(8)];
    Color32::from_rgb(r, g, b)
}

fn age_color(days: Option<u64>) -> Color32 {
    let t = (days.unwrap_or(730) as f32 / 730.0).clamp(0.0, 1.0);
    let (a, b) = ((78.0, 140.0, 196.0), (196.0, 128.0, 70.0));
    Color32::from_rgb(
        (a.0 + (b.0 - a.0) * t) as u8,
        (a.1 + (b.1 - a.1) * t) as u8,
        (a.2 + (b.2 - a.2) * t) as u8,
    )
}

fn swatch(ui: &mut egui::Ui, color: Color32, label: &str) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 2.0, color);
    ui.label(RichText::new(label).small());
    ui.add_space(6.0);
}

/// Follow a list of child indices from the roots; returns the node and its full path.
fn resolve_nav<'a>(tree: &'a [Node], nav: &[usize]) -> Option<(&'a Node, PathBuf)> {
    let (&first, rest) = nav.split_first()?;
    let mut n = tree.get(first)?;
    let mut path = PathBuf::from(&n.name);
    for &i in rest {
        n = n.children.get(i)?;
        path.push(&n.name);
    }
    Some((n, path))
}

/// Remove a deleted path from the tree and shrink its ancestors.
fn remove_from_tree(tree: &mut [Node], path: &Path) {
    for root in tree.iter_mut() {
        if let Ok(rel) = path.strip_prefix(&root.name) {
            let comps: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            if !comps.is_empty() {
                remove_rec(root, &comps);
            }
        }
    }
}

fn remove_rec(node: &mut Node, comps: &[String]) -> (u64, u64) {
    if comps.len() == 1 {
        if let Some(pos) = node.children.iter().position(|c| c.name == comps[0]) {
            let c = node.children.remove(pos);
            node.size = node.size.saturating_sub(c.size);
            node.files = node.files.saturating_sub(c.files);
            return (c.size, c.files);
        }
        return (0, 0);
    }
    if let Some(c) = node.children.iter_mut().find(|c| c.name == comps[0]) {
        let (s, f) = remove_rec(c, &comps[1..]);
        node.size = node.size.saturating_sub(s);
        node.files = node.files.saturating_sub(f);
        (s, f)
    } else {
        (0, 0)
    }
}

struct DiskDraw<'a> {
    pointer: Option<egui::Pos2>,
    hover: Option<Vec<usize>>,
    hover_rect: egui::Rect,
    top_rect: egui::Rect,
    by_type: bool,
    selected: &'a HashSet<PathBuf>,
    now: SystemTime,
    mesh: egui::Mesh,
    labels: Vec<(egui::Rect, egui::Pos2, String, Color32)>,
    outlines: Vec<(egui::Rect, Color32, f32)>,
}

fn shade(c: Color32, f: f32) -> Color32 {
    let m = |v: u8| (v as f32 * f).clamp(0.0, 255.0) as u8;
    Color32::from_rgb(m(c.r()), m(c.g()), m(c.b()))
}

/// Dominant file class among the bytes of `n` not covered by its kept children.
fn residual_class(n: &Node) -> u8 {
    let mut rest = n.cls;
    for k in &n.children {
        for (r, kc) in rest.iter_mut().zip(k.cls.iter()) {
            *r = r.saturating_sub(*kc);
        }
    }
    let mut best = 0usize;
    for i in 1..9 {
        if rest[i] > rest[best] {
            best = i;
        }
    }
    best as u8
}

impl DiskDraw<'_> {
    /// WinDirStat-like "cushion": bright centre, darker edges, light from the top-left.
    fn cushion(&mut self, rect: egui::Rect, color: Color32) {
        let base = self.mesh.vertices.len() as u32;
        if rect.width().min(rect.height()) < 6.0 {
            let c = shade(color, 0.92);
            for p in [rect.left_top(), rect.right_top(), rect.left_bottom(), rect.right_bottom()] {
                self.mesh.colored_vertex(p, c);
            }
            self.mesh.add_triangle(base, base + 1, base + 2);
            self.mesh.add_triangle(base + 1, base + 3, base + 2);
            return;
        }
        let xs = [rect.left(), rect.center().x, rect.right()];
        let ys = [rect.top(), rect.center().y, rect.bottom()];
        const BR: [[f32; 3]; 3] = [[0.78, 0.94, 0.72], [0.94, 1.22, 0.82], [0.72, 0.82, 0.54]];
        for r in 0..3 {
            for c in 0..3 {
                self.mesh.colored_vertex(egui::pos2(xs[c], ys[r]), shade(color, BR[r][c]));
            }
        }
        for r in 0..2u32 {
            for c in 0..2u32 {
                let i = base + r * 3 + c;
                self.mesh.add_triangle(i, i + 1, i + 3);
                self.mesh.add_triangle(i + 1, i + 4, i + 3);
            }
        }
    }

    fn layout(&mut self, children: &[Node], other: u64, other_cls: u8, rect: egui::Rect, base: &Path, idx: &mut Vec<usize>, depth: u32) {
        let mut items: Vec<(usize, f64)> = children
            .iter()
            .enumerate()
            .filter(|(_, c)| c.size > 0)
            .map(|(i, c)| (i, c.size as f64))
            .collect();
        if other > 0 {
            items.push((usize::MAX, other as f64));
        }
        items.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        let sizes: Vec<f64> = items.iter().map(|x| x.1).collect();
        let rects = squarify(&sizes, rect);

        for ((i, _), r) in items.iter().zip(rects) {
            let tile = r.shrink(0.4);
            if tile.width() < 1.0 || tile.height() < 1.0 {
                continue;
            }
            let hov = self.pointer.is_some_and(|p| tile.contains(p));
            if depth == 0 && hov {
                self.top_rect = tile;
            }
            if *i == usize::MAX {
                let color = if self.by_type { class_color(other_cls) } else { age_color(None) };
                self.cushion(tile, color);
                if hov {
                    idx.push(usize::MAX);
                    self.hover = Some(idx.clone());
                    self.hover_rect = tile;
                    idx.pop();
                }
                continue;
            }
            let c = &children[*i];
            idx.push(*i);
            let expand = matches!(c.kind, Kind::Dir) && !c.children.is_empty() && tile.width().min(tile.height()) >= 10.0;
            if expand {
                if hov {
                    self.hover = Some(idx.clone());
                    self.hover_rect = tile;
                }
                // A small gutter around each folder is what makes the hierarchy readable.
                let inset = if tile.width().min(tile.height()) > 16.0 { 1.0 } else { 0.0 };
                let path = base.join(&c.name);
                self.layout(&c.children, c.other, residual_class(c), tile.shrink(inset), &path, idx, depth + 1);
            } else {
                let color = match &c.kind {
                    Kind::Waste { group, .. } => group_color(*group as usize),
                    _ if !self.by_type => age_color(age_days(c.last, self.now)),
                    Kind::File { class } => class_color(*class),
                    Kind::Dir => class_color(residual_class(c)),
                };
                self.cushion(tile, color);
                if hov {
                    self.hover = Some(idx.clone());
                    self.hover_rect = tile;
                }
                if matches!(c.kind, Kind::Waste { .. }) {
                    self.outlines.push((tile.shrink(0.5), Color32::from_white_alpha(200), 1.5));
                }
                if !self.selected.is_empty() && self.selected.contains(&base.join(&c.name)) {
                    self.outlines.push((tile.shrink(1.0), Color32::WHITE, 2.5));
                }
                if tile.width() > 70.0 && tile.height() > 28.0 {
                    let luma = 0.3 * color.r() as f32 + 0.59 * color.g() as f32 + 0.11 * color.b() as f32;
                    let col = if luma > 150.0 { Color32::from_black_alpha(220) } else { Color32::from_white_alpha(235) };
                    self.labels.push((tile, tile.left_top() + egui::vec2(4.0, 2.0), c.name.clone(), col));
                    self.labels.push((tile, tile.left_top() + egui::vec2(4.0, 15.0), fmt_size(c.size), col.gamma_multiply(0.8)));
                }
            }
            idx.pop();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_disk_map(
    ui: &mut egui::Ui,
    children: &[Node],
    other: u64,
    other_cls: u8,
    base: &Path,
    selected: &HashSet<PathBuf>,
    color: DiskColor,
    dark: bool,
    now: SystemTime,
    ctx_target: &mut Option<CtxTarget>,
    can_up: bool,
) -> Option<MapEvent> {
    let (resp, painter) = ui.allocate_painter(ui.available_size(), egui::Sense::click());
    let area = resp.rect;
    painter.rect_filled(area, 0.0, Color32::from_gray(if dark { 24 } else { 205 }));
    let mut d = DiskDraw {
        pointer: resp.hover_pos(),
        hover: None,
        hover_rect: egui::Rect::NOTHING,
        top_rect: egui::Rect::NOTHING,
        by_type: color == DiskColor::Type,
        selected,
        now,
        mesh: egui::Mesh::default(),
        labels: Vec::new(),
        outlines: Vec::new(),
    };
    let mut idx = Vec::new();
    d.layout(children, other, other_cls, area.shrink(1.0), base, &mut idx, 0);

    let mesh = std::mem::take(&mut d.mesh);
    painter.add(egui::Shape::mesh(mesh));
    for (rect, color, w) in &d.outlines {
        painter.rect_stroke(*rect, 0.0, egui::Stroke::new(*w, *color), egui::StrokeKind::Inside);
    }
    let font = egui::FontId::proportional(11.0);
    for (clip, pos, text, col) in &d.labels {
        painter.with_clip_rect(clip.shrink(1.0)).text(*pos, egui::Align2::LEFT_TOP, text, font.clone(), *col);
    }

    // Resolve what is under the pointer, plus every folder above it that can be zoomed into.
    struct Hit<'a> {
        node: Option<&'a Node>,
        path: PathBuf,
        idx: Vec<usize>,
        zoom: Vec<(String, Vec<usize>)>,
    }
    let hit: Option<Hit> = d.hover.as_ref().map(|h| {
        let mut list = children;
        let mut path = base.to_path_buf();
        let mut node = None;
        let mut zoom = Vec::new();
        for (depth, &i) in h.iter().enumerate() {
            match list.get(i) {
                Some(n) => {
                    path = path.join(&n.name);
                    list = &n.children;
                    node = Some(n);
                    if matches!(n.kind, Kind::Dir) && !n.children.is_empty() {
                        zoom.push((n.name.clone(), h[..=depth].to_vec()));
                    }
                }
                None => {
                    node = None; // the "small files" bucket
                    break;
                }
            }
        }
        Hit { node, path, idx: h.clone(), zoom }
    });

    if let Some(h) = &hit {
        // Faint outline of the top-level folder a click would zoom into, strong one on the tile itself.
        if d.top_rect.is_positive() {
            painter.rect_stroke(d.top_rect, 0.0, egui::Stroke::new(1.5, Color32::from_white_alpha(150)), egui::StrokeKind::Inside);
        }
        painter.rect_stroke(d.hover_rect, 0.0, egui::Stroke::new(2.0, Color32::WHITE), egui::StrokeKind::Inside);
        let _ = h;
    }
    let danger_of = |n: &Node, p: &Path| -> u8 {
        match &n.kind {
            Kind::Waste { danger, .. } => *danger,
            Kind::File { .. } => crate::danger::score_file(p, n.last, now).0,
            Kind::Dir => 75,
        }
    };

    let mut event = None;
    if resp.secondary_clicked() {
        *ctx_target = hit.as_ref().map(|h| match h.node {
            Some(n) => CtxTarget { path: h.path.clone(), size: n.size, danger: danger_of(n, &h.path), zoom: h.zoom.clone() },
            // "small files" bucket: offer the containing folder.
            None => CtxTarget {
                path: h.path.clone(),
                size: other,
                danger: 75,
                zoom: h.zoom.clone(),
            },
        });
    }
    if let Some(h) = &hit {
        if resp.clicked() {
            let ctrl = ui.input(|i| i.modifiers.command);
            // Default click: zoom into the top-level folder under the cursor.
            let first = h.idx.first().and_then(|&i| children.get(i));
            let drill_first = first.is_some_and(|n| matches!(n.kind, Kind::Dir) && !n.children.is_empty());
            if !ctrl && drill_first {
                event = Some(MapEvent::Drill(vec![h.idx[0]]));
            } else if let Some(n) = h.node {
                event = Some(MapEvent::Toggle(h.path.clone(), n.size, danger_of(n, &h.path)));
            }
        }
        if let Some(n) = h.node {
            let sel = selected.contains(&h.path);
            resp.clone().on_hover_ui_at_pointer(|ui| {
                ui.set_max_width(460.0);
                ui.strong(h.path.display().to_string());
                ui.label(format!("{}  ·  {} files", fmt_size(n.size), n.files));
                ui.label(format!("Last used {}", fmt_age(age_days(n.last, now))));
                match &n.kind {
                    Kind::Waste { danger, .. } => {
                        ui.colored_label(danger_color(Level::from_score(*danger), dark), format!("Waste candidate, danger {danger}"));
                    }
                    Kind::File { class } => {
                        ui.label(crate::util::CLASS_NAMES[(*class as usize).min(8)]);
                    }
                    Kind::Dir => {}
                }
                if sel {
                    ui.strong("Selected for cleanup");
                }
                ui.weak("Click: zoom into folder · Ctrl+click: select · Right-click: menu");
            });
        } else {
            resp.clone().on_hover_text("Many small files");
        }
    }
    if let Some(e) = map_context_menu(&resp, ctx_target, selected, can_up) {
        event = Some(e);
    }
    event
}

// ---- Growth helpers ----------------------------------------------------------

#[derive(PartialEq, Clone, Copy)]
enum GrowthMode {
    Since,
    Recent,
}

#[derive(PartialEq, Clone, Copy)]
enum DirFilter {
    Grew,
    Shrank,
    Both,
}

#[derive(PartialEq, Clone, Copy)]
enum KindFilter {
    All,
    Folders,
    Files,
}

#[derive(PartialEq, Clone, Copy)]
enum ChangeCol {
    Change,
    Now,
    Before,
    Modified,
    Name,
}

fn fmt_ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

fn window_label(h: u32) -> String {
    match h {
        1 => "1 hour".into(),
        h if h < 48 => format!("{h} hours"),
        h => format!("{} days", h / 24),
    }
}

fn snap_label(s: &history::SnapInfo, now: u64) -> String {
    let roots: Vec<String> = s.roots.iter().map(|r| r.display().to_string()).collect();
    format!("{}  ({})", fmt_ago(now.saturating_sub(s.ts)), roots.join(", "))
}

fn fmt_delta(change: i64) -> String {
    format!("{}{}", if change < 0 { "-" } else { "+" }, fmt_size(change.unsigned_abs()))
}

fn delta_color(change: i64, dark: bool) -> Color32 {
    match (change >= 0, dark) {
        (true, true) => Color32::from_rgb(222, 140, 96),
        (true, false) => Color32::from_rgb(176, 82, 24),
        (false, true) => Color32::from_rgb(110, 184, 150),
        (false, false) => Color32::from_rgb(40, 124, 84),
    }
}

#[allow(clippy::too_many_arguments)]
fn change_table(
    ui: &mut egui::Ui,
    rows: &[&ChangeRow],
    since: bool,
    keys: &mut Vec<(ChangeCol, bool)>,
    selected: &mut HashSet<PathBuf>,
    extra: &mut HashMap<PathBuf, (u64, u8)>,
    res: &ScanResult,
    elapsed_days: f64,
) {
    if rows.is_empty() {
        ui.add_space(20.0);
        ui.weak("Nothing matches the current filters.");
        return;
    }
    let dark = ui.visuals().dark_mode;
    let now = SystemTime::now();
    let mut order: Vec<&ChangeRow> = rows.to_vec();
    order.sort_by(|a, b| {
        for (col, asc) in keys.iter() {
            let o = match col {
                ChangeCol::Change => a.change.cmp(&b.change),
                ChangeCol::Now => a.now.cmp(&b.now),
                ChangeCol::Before => a.before.cmp(&b.before),
                ChangeCol::Modified => a.modified.cmp(&b.modified),
                ChangeCol::Name => a.path.cmp(&b.path),
            };
            let o = if *asc { o } else { o.reverse() };
            if o != std::cmp::Ordering::Equal {
                return o;
            }
        }
        std::cmp::Ordering::Equal
    });

    let mut toggled: Vec<(PathBuf, u64, bool)> = Vec::new();
    let mut builder = TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .column(Column::exact(28.0))
        .column(Column::exact(110.0))
        .column(Column::exact(90.0));
    builder = if since {
        builder.column(Column::exact(90.0)).column(Column::exact(100.0))
    } else {
        builder.column(Column::exact(110.0))
    };
    builder
        .column(Column::remainder().clip(true))
        .header(24.0, |mut h| {
            h.col(|_| {});
            h.col(|ui| sort_header(ui, if since { "Change" } else { "Modified data" }, ChangeCol::Change, keys, false));
            h.col(|ui| sort_header(ui, "Size now", ChangeCol::Now, keys, false));
            if since {
                h.col(|ui| sort_header(ui, "Before", ChangeCol::Before, keys, false));
                h.col(|ui| { ui.strong("Per day"); });
            } else {
                h.col(|ui| sort_header(ui, "Last modified", ChangeCol::Modified, keys, false));
            }
            h.col(|ui| sort_header(ui, "Item", ChangeCol::Name, keys, true));
        })
        .body(|body| {
            body.rows(40.0, order.len(), |mut row| {
                let r = order[row.index()];
                row.col(|ui| {
                    let mut on = selected.contains(&r.path);
                    if ui.checkbox(&mut on, "").changed() {
                        toggled.push((r.path.clone(), r.now, r.is_dir));
                    }
                });
                row.col(|ui| {
                    let t = format!("{}{}", if r.approx { "~" } else { "" }, fmt_delta(if since { r.change } else { r.change.abs() }));
                    let t = if since { t } else { t.trim_start_matches('+').to_string() };
                    ui.label(RichText::new(t).strong().color(delta_color(if since { r.change } else { 1 }, dark)));
                });
                row.col(|ui| { ui.label(fmt_size(r.now)); });
                if since {
                    row.col(|ui| {
                        if r.before == 0 { ui.weak("new"); } else { ui.label(fmt_size(r.before)); }
                    });
                    row.col(|ui| {
                        let per_day = (r.change as f64 / elapsed_days) as i64;
                        ui.label(RichText::new(format!("{}/d", fmt_delta(per_day))).color(delta_color(r.change, dark)));
                    });
                } else {
                    row.col(|ui| {
                        let secs = r.modified.and_then(|m| now.duration_since(m).ok()).map(|d| d.as_secs());
                        ui.label(secs.map(fmt_ago).unwrap_or_else(|| "unknown".into()));
                    });
                }
                row.col(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        let kind = if r.is_dir { "Folder" } else { "File" };
                        ui.add(egui::Label::new(RichText::new(kind).small().weak()));
                        let resp = ui.add(egui::Label::new(r.path.display().to_string()).truncate().sense(egui::Sense::click()));
                        resp.clone().on_hover_text(r.path.display().to_string());
                        resp.context_menu(|ui| {
                            if ui.button("Open in file explorer").clicked() {
                                crate::util::reveal_in_file_manager(&r.path);
                                ui.close();
                            }
                            if ui.button("Copy path").clicked() {
                                ui.ctx().copy_text(r.path.display().to_string());
                                ui.close();
                            }
                        });
                    });
                });
            });
        });
    for (path, size, is_dir) in toggled {
        let danger = if is_dir { 75 } else { crate::danger::score_file(&path, None, now).0 };
        toggle_sel(selected, extra, res, path, size, danger);
    }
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
