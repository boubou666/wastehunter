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

#[derive(Default)]
pub struct ScanResult {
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
}

impl Stats {
    fn merge(a: Stats, b: Stats) -> Stats {
        Stats {
            size: a.size + b.size,
            files: a.files + b.files,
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
    roots.par_iter().for_each(|r| walk(r, &ctx));

    let mut findings = ctx.findings.into_inner().unwrap();
    let mut files = ctx.files.into_inner().unwrap();
    findings.sort_by(|a, b| b.size.cmp(&a.size));
    files.sort_by(|a, b| b.size.cmp(&a.size));
    ScanResult {
        findings,
        files,
        total_files: progress.files.load(Ordering::Relaxed),
        total_bytes: progress.bytes.load(Ordering::Relaxed),
        elapsed: start.elapsed(),
        cancelled: progress.cancel.load(Ordering::Relaxed),
    }
}

fn walk(dir: &Path, ctx: &Ctx) {
    if ctx.progress.cancel.load(Ordering::Relaxed) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    if let Ok(mut cur) = ctx.progress.current.try_lock() {
        *cur = dir.to_string_lossy().into_owned();
    }

    let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut local_files = Vec::new();
    let mut local_findings = Vec::new();
    let (mut nfiles, mut nbytes) = (0u64, 0u64);

    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if ft.is_symlink() {
            names.insert(name);
            continue;
        }
        if ft.is_dir() {
            subdirs.push((entry.path(), name.clone()));
        } else if ft.is_file() {
            let Ok(md) = entry.metadata() else { continue };
            let size = md.len();
            nfiles += 1;
            nbytes += size;
            let path = entry.path();
            let la = last_activity(&md);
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
    let mut descend: Vec<PathBuf> = Vec::new();
    let mut matched: Vec<(PathBuf, &'static crate::rules::Rule)> = Vec::new();
    for (path, name) in subdirs {
        if should_skip(&path, &name) {
            continue;
        }
        let sib = |n: &str| names.contains(n);
        match ctx.rules.find(&path, &name, &sib) {
            Some(rule) => matched.push((path, rule)),
            None => descend.push(path),
        }
    }

    let measured: Vec<Finding> = matched
        .par_iter()
        .filter_map(|(path, rule)| {
            let st = dir_stats(path, ctx);
            if st.size == 0 {
                return None;
            }
            let (danger, reasons) = score_rule(rule, path, st.newest, ctx.now);
            Some(Finding {
                path: path.clone(),
                category: rule.category,
                rule_name: rule.name,
                size: st.size,
                file_count: st.files,
                last_activity: st.newest,
                danger,
                reasons,
            })
        })
        .collect();
    local_findings.extend(measured);

    if !local_findings.is_empty() {
        ctx.findings.lock().unwrap().extend(local_findings);
    }
    if !local_files.is_empty() {
        ctx.files.lock().unwrap().extend(local_files);
    }
    descend.par_iter().for_each(|d| walk(d, ctx));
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
            st.size += md.len();
            st.files += 1;
            let la = last_activity(&md);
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
        let _ = fs::remove_dir_all(&tmp);
        assert_eq!(res.findings.len(), 2, "{:?}", res.findings);
        assert_eq!(res.findings[0].size, 2000);
        assert_eq!(res.findings[1].size, 1000);
    }
}
