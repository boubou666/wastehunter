//! Parallel disk scanner. Walks the chosen roots, recognises "waste" directories via
//! the rule base (without descending into them), and collects big files for the
//! "large" / "untouched" views.

use crate::danger::{score_file, score_rule};
use crate::rules::{Category, RuleIndex};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use rayon::prelude::*;

/// Files at least this big are remembered for the large/untouched views.
pub const MIN_TRACKED_FILE: u64 = 5 * 1024 * 1024;
/// Log/temp-like files at least this big are reported as waste.
const MIN_LOG_FILE: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Finding {
    pub path: PathBuf,
    pub category: Category,
    pub rule_name: &'static str,
    pub size: u64,
    pub file_count: u64,
    pub last_activity: Option<SystemTime>,
    pub danger: u8,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub path: PathBuf,
    pub size: u64,
    pub last_activity: Option<SystemTime>,
    pub danger: u8,
    pub reasons: Vec<String>,
}

/// Items smaller than this are folded into their parent's `other` bucket to bound memory.
pub const TREE_MIN: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub enum Kind {
    Dir,
    File { class: u8 },
    /// A directory recognised as waste (not expanded).
    Waste { group: u8, danger: u8 },
}

/// Pruned directory tree used for the full-disk treemap. Roots carry their full path as name.
#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub files: u64,
    pub last: Option<SystemTime>,
    /// Newest modification time (not access time) anywhere below this node.
    pub modified: Option<SystemTime>,
    /// Bytes in children/files too small to be kept as nodes.
    pub other: u64,
    /// Bytes per file class (see `util::file_class`) for everything below this node.
    pub cls: [u64; 9],
    pub children: Vec<Node>,
}

#[derive(Default)]
pub struct ScanResult {
    /// Unix time of the snapshot saved for this scan (0 if none).
    pub snapshot_ts: u64,
    pub tree: Vec<Node>,
    pub findings: Vec<Finding>,
    pub files: Vec<FileEntry>,
    pub total_files: u64,
    pub total_bytes: u64,
    pub elapsed: Duration,
    pub cancelled: bool,
}

#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub cancel: AtomicBool,
    pub current: Mutex<String>,
}

struct Ctx<'a> {
    rules: RuleIndex,
    progress: &'a Progress,
    now: SystemTime,
    findings: Mutex<Vec<Finding>>,
    files: Mutex<Vec<FileEntry>>,
}

#[derive(Default, Clone, Copy)]
struct Stats {
    size: u64,
    files: u64,
    newest: Option<SystemTime>,
    modified: Option<SystemTime>,
}

impl Stats {
    fn merge(a: Stats, b: Stats) -> Stats {
        Stats {
            size: a.size + b.size,
            files: a.files + b.files,
            modified: a.modified.max(b.modified),
            newest: match (a.newest, b.newest) {
                (Some(x), Some(y)) => Some(x.max(y)),
                (x, None) => x,
                (None, y) => y,
            },
        }
    }
}

/// Newest of modified/accessed. Access times are unreliable (noatime, Windows defaults),
/// so taking the max only ever makes a file look *more* recently used = safer.
fn last_activity(md: &fs::Metadata) -> Option<SystemTime> {
    match (md.modified().ok(), md.accessed().ok()) {
        (Some(m), Some(a)) => Some(m.max(a)),
        (m, a) => m.or(a),
    }
}

/// Drop roots that live inside another selected root.
pub fn dedupe_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter(|r| !roots.iter().any(|o| o != *r && r.starts_with(o)))
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect()
}

fn should_skip(path: &Path, lower_name: &str) -> bool {
    if matches!(lower_name, "$recycle.bin" | "system volume information" | "$windows.~bt" | "$winreagent") {
        return true;
    }
    // Top-level OS directories.
    let at_top = path.parent().is_some_and(|p| p.parent().is_none());
    at_top && matches!(lower_name, "windows" | "proc" | "sys" | "dev" | "run" | "system" | "snap" | "boot")
}

pub fn scan(roots: &[PathBuf], progress: &Progress) -> ScanResult {
    let start = Instant::now();
    let ctx = Ctx {
        rules: RuleIndex::new(),
        progress,
        now: SystemTime::now(),
        findings: Mutex::new(Vec::new()),
        files: Mutex::new(Vec::new()),
    };
    let roots = dedupe_roots(roots);
    let tree: Vec<Node> = roots
        .par_iter()
        .map(|r| walk(r, r.to_string_lossy().into_owned(), &ctx))
        .collect();

    let mut findings = ctx.findings.into_inner().unwrap();
    let mut files = ctx.files.into_inner().unwrap();
    findings.sort_by(|a, b| b.size.cmp(&a.size));
    files.sort_by(|a, b| b.size.cmp(&a.size));
    let mut tree = tree;
    tree.sort_by(|a, b| b.size.cmp(&a.size));
    ScanResult {
        snapshot_ts: 0,
        tree,
        findings,
        files,
        total_files: progress.files.load(Ordering::Relaxed),
        total_bytes: progress.bytes.load(Ordering::Relaxed),
        elapsed: start.elapsed(),
        cancelled: progress.cancel.load(Ordering::Relaxed),
    }
}

fn walk(dir: &Path, name: String, ctx: &Ctx) -> Node {
    let mut node = Node { name, kind: Kind::Dir, size: 0, files: 0, last: None, modified: None, other: 0, cls: [0; 9], children: Vec::new() };
    if ctx.progress.cancel.load(Ordering::Relaxed) {
        return node;
    }
    let Ok(rd) = fs::read_dir(dir) else { return node };
    if let Ok(mut cur) = ctx.progress.current.try_lock() {
        *cur = dir.to_string_lossy().into_owned();
    }

    let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut local_files = Vec::new();
    let mut local_findings = Vec::new();
    let mut kids: Vec<Node> = Vec::new();
    let (mut nfiles, mut nbytes) = (0u64, 0u64);
    let mut newest: Option<SystemTime> = None;
    let mut newest_mod: Option<SystemTime> = None;

    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let fname = entry.file_name().to_string_lossy().into_owned();
        let name = fname.to_lowercase();
        if ft.is_symlink() {
            names.insert(name);
            continue;
        }
        if ft.is_dir() {
            subdirs.push((entry.path(), name.clone()));
        } else if ft.is_file() {
            let Ok(md) = entry.metadata() else { continue };
            let size = crate::util::disk_size(&entry, &md);
            nfiles += 1;
            nbytes += size;
            let path = entry.path();
            let la = last_activity(&md);
            let mt = md.modified().ok();
            newest = newest.max(la);
            newest_mod = newest_mod.max(mt);
            let class = crate::util::file_class(name.rsplit_once('.').map(|x| x.1).unwrap_or(""));
            node.cls[class as usize] += size;
            if size >= TREE_MIN {
                let mut cls = [0u64; 9];
                cls[class as usize] = size;
                kids.push(Node {
                    name: fname,
                    kind: Kind::File { class },
                    size,
                    files: 1,
                    last: la,
                    modified: mt,
                    other: 0,
                    cls,
                    children: Vec::new(),
                });
            } else {
                node.other += size;
            }
            if size >= MIN_LOG_FILE && is_log_like(&name) {
                let (danger, reasons) = score_file(&path, la, ctx.now);
                let danger = danger.min(20);
                local_findings.push(Finding {
                    path: path.clone(),
                    category: Category::Logs,
                    rule_name: "Log / dump / temp file",
                    size,
                    file_count: 1,
                    last_activity: la,
                    danger,
                    reasons,
                });
            } else if size >= MIN_TRACKED_FILE {
                let (danger, reasons) = score_file(&path, la, ctx.now);
                local_files.push(FileEntry { path, size, last_activity: la, danger, reasons });
            }
        }
        names.insert(name);
    }
    ctx.progress.files.fetch_add(nfiles, Ordering::Relaxed);
    ctx.progress.bytes.fetch_add(nbytes, Ordering::Relaxed);

    // Split sub-directories into "waste" (measured, not descended) and ordinary ones.
    let mut descend: Vec<(PathBuf, String)> = Vec::new();
    let mut matched: Vec<(PathBuf, &'static crate::rules::Rule)> = Vec::new();
    for (path, lname) in subdirs {
        if should_skip(&path, &lname) {
            continue;
        }
        let sib = |n: &str| names.contains(n);
        match ctx.rules.find(&path, &lname, &sib) {
            Some(rule) => matched.push((path, rule)),
            None => {
                let orig = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or(lname);
                descend.push((path, orig))
            }
        }
    }

    let measured: Vec<(Finding, Node)> = matched
        .par_iter()
        .filter_map(|(path, rule)| {
            let st = dir_stats(path, ctx);
            if st.size == 0 {
                return None;
            }
            let (danger, reasons) = score_rule(rule, path, st.newest, ctx.now);
            let finding = Finding {
                path: path.clone(),
                category: rule.category,
                rule_name: rule.name,
                size: st.size,
                file_count: st.files,
                last_activity: st.newest,
                danger,
                reasons,
            };
            let group = Category::ALL.iter().position(|c| *c == rule.category).unwrap_or(0) as u8;
            let node = Node {
                name: path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
                kind: Kind::Waste { group, danger },
                size: st.size,
                files: st.files,
                last: st.newest,
                modified: st.modified,
                other: 0,
                cls: [0; 9],
                children: Vec::new(),
            };
            Some((finding, node))
        })
        .collect();
    for (f, n) in measured {
        local_findings.push(f);
        kids.push(n);
    }

    if !local_findings.is_empty() {
        ctx.findings.lock().unwrap().extend(local_findings);
    }
    if !local_files.is_empty() {
        ctx.files.lock().unwrap().extend(local_files);
    }
    let subs: Vec<Node> = descend.par_iter().map(|(d, n)| walk(d, n.clone(), ctx)).collect();
    kids.extend(subs);

    // Totals first, then prune small children into `other`.
    node.size = nbytes + kids.iter().filter(|k| !matches!(k.kind, Kind::File { .. })).map(|k| k.size).sum::<u64>();
    node.files = nfiles + kids.iter().filter(|k| !matches!(k.kind, Kind::File { .. })).map(|k| k.files).sum::<u64>();
    for k in &kids {
        if !matches!(k.kind, Kind::File { .. }) {
            newest = newest.max(k.last);
        }
    }
    node.last = newest;
    node.modified = kids.iter().map(|k| k.modified).fold(newest_mod, |a, b| a.max(b));
    for k in kids.iter().filter(|k| !matches!(k.kind, Kind::File { .. })) {
        for i in 0..9 {
            node.cls[i] += k.cls[i];
        }
    }
    let (keep, small): (Vec<Node>, Vec<Node>) = kids.into_iter().partition(|k| k.size >= TREE_MIN);
    for k in small {
        if !matches!(k.kind, Kind::File { .. }) {
            node.other += k.size;
        }
    }
    node.children = keep;
    node.children.sort_by(|a, b| b.size.cmp(&a.size));
    node
}

fn is_log_like(lower_name: &str) -> bool {
    lower_name.ends_with(".log")
        || lower_name.ends_with(".tmp")
        || lower_name.ends_with(".dmp")
        || lower_name.ends_with(".hprof")
        || lower_name.starts_with("core.")
        || lower_name.starts_with("hs_err_pid")
}

fn dir_stats(dir: &Path, ctx: &Ctx) -> Stats {
    if ctx.progress.cancel.load(Ordering::Relaxed) {
        return Stats::default();
    }
    let Ok(rd) = fs::read_dir(dir) else { return Stats::default() };
    let mut st = Stats::default();
    let mut subdirs = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            subdirs.push(entry.path());
        } else if let Ok(md) = entry.metadata() {
            st.size += crate::util::disk_size(&entry, &md);
            st.files += 1;
            let la = last_activity(&md);
            st.modified = st.modified.max(md.modified().ok());
            st.newest = match (st.newest, la) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, None) => a,
                (None, b) => b,
            };
        }
    }
    ctx.progress.files.fetch_add(st.files, Ordering::Relaxed);
    ctx.progress.bytes.fetch_add(st.size, Ordering::Relaxed);
    let sub = subdirs
        .par_iter()
        .map(|d| dir_stats(d, ctx))
        .reduce(Stats::default, Stats::merge);
    Stats::merge(st, sub)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn finds_node_modules_and_target() {
        let tmp = std::env::temp_dir().join(format!("wh_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let proj = tmp.join("proj");
        fs::create_dir_all(proj.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(proj.join("target/debug")).unwrap();
        fs::write(proj.join("package.json"), "{}").unwrap();
        fs::write(proj.join("Cargo.toml"), "").unwrap();
        fs::File::create(proj.join("node_modules/pkg/a.js")).unwrap().write_all(&[0u8; 1000]).unwrap();
        fs::File::create(proj.join("target/debug/b.bin")).unwrap().write_all(&[0u8; 2000]).unwrap();
        let p = Progress::default();
        let res = scan(&[tmp.clone()], &p);
        assert_eq!(res.tree.len(), 1);
        assert_eq!(res.tree[0].size, 3002); // 1000 + 2000 + package.json (2 bytes)
        let _ = fs::remove_dir_all(&tmp);
        assert_eq!(res.findings.len(), 2, "{:?}", res.findings);
        assert_eq!(res.findings[0].size, 2000);
        assert_eq!(res.findings[1].size, 1000);
    }
}
