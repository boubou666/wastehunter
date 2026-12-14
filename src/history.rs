//! Scan snapshots on disk, diffing between them, and "recently modified" queries on the scan tree.

use crate::scanner::{Kind, Node};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Only items at least this big are stored in snapshots (keeps them small).
pub const SNAP_MIN: u64 = 32 * 1024 * 1024;
const KEEP: usize = 30;

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn default_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("WasteHunter").join("snapshots"))
}

#[derive(Clone, Debug)]
pub struct SnapInfo {
    pub ts: u64,
    pub path: PathBuf,
    pub roots: Vec<PathBuf>,
}

/// One row of a change list (growth between scans, or recently modified data).
#[derive(Clone, Debug)]
pub struct ChangeRow {
    pub path: PathBuf,
    /// Signed bytes: growth since the baseline, or bytes modified within the window.
    pub change: i64,
    pub now: u64,
    pub before: u64,
    pub modified: Option<SystemTime>,
    pub is_dir: bool,
    /// True when one child accounts for most of this folder's change (hidden in "deepest only" mode).
    pub explained: bool,
    /// Size is an estimate (waste folders touched recently).
    pub approx: bool,
}

/// Flatten the tree into (path, size, is_dir) for every node of at least `min` bytes.
pub fn flatten(tree: &[Node], min: u64) -> Vec<(PathBuf, u64, bool)> {
    fn rec(n: &Node, path: PathBuf, min: u64, out: &mut Vec<(PathBuf, u64, bool)>) {
        out.push((path.clone(), n.size, !matches!(n.kind, Kind::File { .. })));
        for c in &n.children {
            if c.size < min {
                break; // children are sorted by size, descending
            }
            rec(c, path.join(&c.name), min, out);
        }
    }
    let mut out = Vec::new();
    for r in tree.iter().filter(|r| r.size >= min) {
        rec(r, PathBuf::from(&r.name), min, &mut out);
    }
    out
}

pub fn save_to(dir: &Path, tree: &[Node], roots: &[PathBuf], ts: u64) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let file = dir.join(format!("{ts}.tsv"));
    let mut w = BufWriter::new(fs::File::create(&file)?);
    writeln!(w, "#wastehunter-snapshot\t1")?;
    write!(w, "#roots")?;
    for r in roots {
        write!(w, "\t{}", r.display())?;
    }
    writeln!(w)?;
    for (p, size, is_dir) in flatten(tree, SNAP_MIN) {
        writeln!(w, "{}\t{}\t{}", size, if is_dir { 'D' } else { 'F' }, p.display())?;
    }
    w.flush()?;
    // Keep only the newest KEEP snapshots.
    let mut all = list_in(dir);
    all.sort_by_key(|s| std::cmp::Reverse(s.ts));
    for old in all.into_iter().skip(KEEP) {
        let _ = fs::remove_file(old.path);
    }
    Ok(())
}

pub fn save(tree: &[Node], roots: &[PathBuf], ts: u64) -> std::io::Result<()> {
    match default_dir() {
        Some(d) => save_to(&d, tree, roots, ts),
        None => Err(std::io::Error::other("no data directory")),
    }
}

/// Snapshots in `dir`, newest first.
pub fn list_in(dir: &Path) -> Vec<SnapInfo> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let path = e.path();
        let Some(ts) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u64>().ok()) else { continue };
        if path.extension().is_none_or(|x| x != "tsv") {
            continue;
        }
        let Ok(f) = fs::File::open(&path) else { continue };
        let mut lines = BufReader::new(f).lines();
        let _ = lines.next();
        let roots = match lines.next() {
            Some(Ok(l)) => l.split('\t').skip(1).map(PathBuf::from).collect(),
            _ => Vec::new(),
        };
        out.push(SnapInfo { ts, path, roots });
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.ts));
    out
}

pub fn list() -> Vec<SnapInfo> {
    default_dir().map(|d| list_in(&d)).unwrap_or_default()
}

pub fn load(info: &SnapInfo) -> HashMap<PathBuf, (u64, bool)> {
    let mut map = HashMap::new();
    let Ok(f) = fs::File::open(&info.path) else { return map };
    for line in BufReader::new(f).lines().map_while(Result::ok) {
        if line.starts_with('#') {
            continue;
        }
        let mut it = line.splitn(3, '\t');
        let (Some(size), Some(kind), Some(path)) = (it.next(), it.next(), it.next()) else { continue };
        if let Ok(size) = size.parse::<u64>() {
            map.insert(PathBuf::from(path), (size, kind == "D"));
        }
    }
    map
}

/// Compare the current flattened tree with a baseline. Only paths covered by both scans are compared.
pub fn diff(
    cur: &[(PathBuf, u64, bool)],
    base: &HashMap<PathBuf, (u64, bool)>,
    cur_roots: &[PathBuf],
    base_roots: &[PathBuf],
) -> Vec<ChangeRow> {
    let covered = |p: &Path, roots: &[PathBuf]| roots.iter().any(|r| p.starts_with(r));
    let mut now_map: HashMap<&Path, (u64, bool)> = HashMap::new();
    for (p, s, d) in cur {
        if covered(p, base_roots) {
            now_map.insert(p.as_path(), (*s, *d));
        }
    }
    let mut rows: HashMap<PathBuf, ChangeRow> = HashMap::new();
    let mut add = |path: &Path, now: u64, before: u64, is_dir: bool| {
        let change = now as i64 - before as i64;
        if change != 0 {
            rows.insert(
                path.to_path_buf(),
                ChangeRow { path: path.to_path_buf(), change, now, before, modified: None, is_dir, explained: false, approx: false },
            );
        }
    };
    for (p, (s, d)) in &now_map {
        let before = base.get(*p).map_or(0, |b| b.0);
        add(p, *s, before, *d);
    }
    for (p, (s, d)) in base {
        if !now_map.contains_key(p.as_path()) && covered(p, cur_roots) {
            add(p, 0, *s, *d);
        }
    }
    // "Explained by a child": a folder whose change is mostly one child's change.
    let mut best: HashMap<PathBuf, i64> = HashMap::new();
    for r in rows.values() {
        if let Some(parent) = r.path.parent() {
            if rows.contains_key(parent) {
                let e = best.entry(parent.to_path_buf()).or_insert(0);
                if r.change > 0 { *e = (*e).max(r.change) } else { *e = (*e).min(r.change) }
            }
        }
    }
    let mut out: Vec<ChangeRow> = rows.into_values().collect();
    for r in &mut out {
        if let Some(b) = best.get(&r.path) {
            r.explained = if r.change > 0 { *b as f64 >= 0.7 * r.change as f64 } else { *b as f64 <= 0.7 * r.change as f64 };
        }
    }
    out
}

/// Files (>= the scan's tree threshold) and folders with data modified at or after `cutoff`.
pub fn recent(tree: &[Node], cutoff: SystemTime) -> Vec<ChangeRow> {
    fn rec(n: &Node, path: PathBuf, cutoff: SystemTime, out: &mut Vec<ChangeRow>) -> u64 {
        if n.modified.is_none_or(|m| m < cutoff) {
            return 0;
        }
        match n.kind {
            Kind::File { .. } => {
                out.push(ChangeRow { path, change: n.size as i64, now: n.size, before: 0, modified: n.modified, is_dir: false, explained: false, approx: false });
                n.size
            }
            Kind::Waste { .. } => {
                out.push(ChangeRow { path, change: n.size as i64, now: n.size, before: 0, modified: n.modified, is_dir: true, explained: false, approx: true });
                n.size
            }
            Kind::Dir => {
                let (mut total, mut max_child) = (0u64, 0u64);
                for c in &n.children {
                    let r = rec(c, path.join(&c.name), cutoff, out);
                    total += r;
                    max_child = max_child.max(r);
                }
                if total > 0 {
                    out.push(ChangeRow {
                        path,
                        change: total as i64,
                        now: n.size,
                        before: 0,
                        modified: n.modified,
                        is_dir: true,
                        explained: max_child as f64 >= 0.7 * total as f64,
                        approx: false,
                    });
                }
                total
            }
        }
    }
    let mut out = Vec::new();
    for r in tree {
        rec(r, PathBuf::from(&r.name), cutoff, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, kind: Kind, size: u64, children: Vec<Node>) -> Node {
        Node { name: name.into(), kind, size, files: 1, last: None, modified: Some(SystemTime::now()), other: 0, cls: [0; 9], children }
    }

    #[test]
    fn snapshot_roundtrip_and_diff() {
        let mb = 1024 * 1024u64;
        let dir = std::env::temp_dir().join(format!("wh_snap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mk = |big: u64| {
            vec![node("/r", Kind::Dir, big + 100 * mb, vec![
                node("logs", Kind::Dir, big, vec![node("a.log", Kind::File { class: 0 }, big, vec![])]),
                node("static", Kind::Dir, 100 * mb, vec![]),
            ])]
        };
        let roots = vec![PathBuf::from("/r")];
        save_to(&dir, &mk(50 * mb), &roots, 1000).unwrap();
        let snaps = list_in(&dir);
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].roots, roots);
        let base = load(&snaps[0]);
        let cur = flatten(&mk(250 * mb), SNAP_MIN);
        let rows = diff(&cur, &base, &roots, &roots);
        let by = |p: &str| rows.iter().find(|r| r.path == Path::new(p)).unwrap();
        assert_eq!(by("/r/logs/a.log").change, 200 * mb as i64);
        assert_eq!(by("/r/logs").change, 200 * mb as i64);
        assert!(by("/r/logs").explained, "folder fully explained by its file");
        assert!(!by("/r/logs/a.log").explained);
        assert!(rows.iter().all(|r| r.path != Path::new("/r/static")), "unchanged items are not listed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_only_counts_new_data() {
        let old = SystemTime::now() - std::time::Duration::from_secs(10 * 86_400);
        let mut f_old = node("old.bin", Kind::File { class: 0 }, 5_000_000, vec![]);
        f_old.modified = Some(old);
        let f_new = node("new.bin", Kind::File { class: 0 }, 2_000_000, vec![]);
        let mut root = node("/r", Kind::Dir, 7_000_000, vec![f_old, f_new]);
        root.modified = Some(SystemTime::now());
        let rows = recent(&[root], SystemTime::now() - std::time::Duration::from_secs(86_400));
        assert!(rows.iter().any(|r| r.path.ends_with("new.bin")));
        assert!(!rows.iter().any(|r| r.path.ends_with("old.bin")));
        let dir_row = rows.iter().find(|r| r.is_dir).unwrap();
        assert_eq!(dir_row.change, 2_000_000);
    }
}
