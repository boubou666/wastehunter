//! Danger score: 0 (delete without thinking) .. 100 (you will very likely regret it).

use crate::rules::Rule;
use crate::util::age_days;
use std::path::Path;
use std::time::SystemTime;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Safe,
    Low,
    Medium,
    High,
    Critical,
}

impl Level {
    pub fn from_score(s: u8) -> Self {
        match s {
            0..=20 => Level::Safe,
            21..=40 => Level::Low,
            41..=60 => Level::Medium,
            61..=80 => Level::High,
            _ => Level::Critical,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Level::Safe => "Safe",
            Level::Low => "Low",
            Level::Medium => "Medium",
            Level::High => "High",
            Level::Critical => "Critical",
        }
    }
}

fn has_component(path: &Path, names: &[&str]) -> bool {
    path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy().to_lowercase();
        names.contains(&s.as_str())
    })
}

fn adjust(score: &mut i32, reasons: &mut Vec<String>, delta: i32, why: &str) {
    *score += delta;
    reasons.push(format!("{:+} {}", delta, why));
}

/// Score a directory matched by a rule.
pub fn score_rule(
    rule: &Rule,
    path: &Path,
    last_activity: Option<SystemTime>,
    now: SystemTime,
) -> (u8, Vec<String>) {
    let mut score = rule.danger as i32;
    let mut reasons = vec![format!("{} base: {}", rule.danger, rule.why)];
    match age_days(last_activity, now) {
        Some(d) if d < 3 => adjust(&mut score, &mut reasons, 20, "modified in the last 3 days (probably in use)"),
        Some(d) if d < 30 => adjust(&mut score, &mut reasons, 10, "modified in the last 30 days"),
        Some(d) if d > 365 => adjust(&mut score, &mut reasons, -10, "untouched for over a year"),
        Some(d) if d > 180 => adjust(&mut score, &mut reasons, -5, "untouched for over 6 months"),
        _ => {}
    }
    if has_component(path, &["documents", "desktop"]) {
        adjust(&mut score, &mut reasons, 5, "located in Documents/Desktop");
    }
    reasons.push(format!("How to get it back: {}", rule.regen));
    (score.clamp(0, 100) as u8, reasons)
}

/// Score an arbitrary user file (large / untouched file lists).
pub fn score_file(
    path: &Path,
    last_activity: Option<SystemTime>,
    now: SystemTime,
) -> (u8, Vec<String>) {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let (base, kind): (i32, &str) = match ext.as_str() {
        "tmp" | "temp" | "log" | "dmp" | "swp" | "crash" | "etl" | "old" | "bak" => (15, "temporary/log-like file"),
        "gguf" | "safetensors" | "ckpt" | "onnx" | "pt" | "pth" | "h5" | "tflite" => (40, "model weights (re-downloadable if public, lost if you trained them)"),
        "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "xz" | "bz2" | "iso" | "img" | "exe" | "msi" | "dmg" | "pkg" | "deb" | "rpm" | "appimage" => (30, "archive/installer (often re-downloadable)"),
        "mp4" | "mkv" | "mov" | "avi" | "mp3" | "flac" | "wav" | "jpg" | "jpeg" | "png" | "heic" | "raw" | "psd" => (65, "personal media (likely irreplaceable)"),
        "vmdk" | "vdi" | "qcow2" | "vhd" | "vhdx" => (70, "virtual machine disk"),
        "csv" | "parquet" | "jsonl" | "json" | "arrow" | "npy" | "npz" | "pkl" => (50, "data file (may be generated, may be a dataset)"),
        "sqlite" | "sqlite3" | "db" | "mdb" | "kdbx" | "pem" | "key" | "pfx" | "wallet" => (90, "database/credential file"),
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pdf" | "odt" | "txt" | "md" | "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "java" | "go" | "cs" => (85, "document or source file"),
        _ => (60, "unknown file type"),
    };
    let mut score = base;
    let mut reasons = vec![format!("{base} base: {kind}")];
    match age_days(last_activity, now) {
        Some(d) if d < 30 => adjust(&mut score, &mut reasons, 15, "used in the last 30 days"),
        Some(d) if d > 730 => adjust(&mut score, &mut reasons, -10, "untouched for over 2 years"),
        Some(d) if d > 365 => adjust(&mut score, &mut reasons, -5, "untouched for over a year"),
        _ => {}
    }
    if has_component(path, &["documents", "desktop", "pictures", "photos", "dcim", "onedrive"]) {
        adjust(&mut score, &mut reasons, 10, "inside a personal folder");
    }
    if has_component(path, &["downloads"]) {
        adjust(&mut score, &mut reasons, -10, "inside Downloads");
    }
    (score.clamp(0, 100) as u8, reasons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn levels() {
        assert_eq!(Level::from_score(0), Level::Safe);
        assert_eq!(Level::from_score(21), Level::Low);
        assert_eq!(Level::from_score(100), Level::Critical);
    }

    #[test]
    fn documents_are_dangerous_and_old_downloads_less_so() {
        let now = SystemTime::now();
        let old = now - Duration::from_secs(800 * 86_400);
        let (doc, _) = score_file(Path::new("/h/u/Documents/thesis.docx"), Some(now), now);
        let (zip, _) = score_file(Path::new("/h/u/Downloads/app.zip"), Some(old), now);
        assert!(doc > 80 && zip < 20, "doc={doc} zip={zip}");
    }
}
