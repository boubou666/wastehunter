use std::time::SystemTime;

pub fn fmt_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{} B", bytes) } else { format!("{:.1} {}", v, UNITS[u]) }
}

pub fn age_days(t: Option<SystemTime>, now: SystemTime) -> Option<u64> {
    t.and_then(|t| now.duration_since(t).ok()).map(|d| d.as_secs() / 86_400)
}

pub fn fmt_age(days: Option<u64>) -> String {
    match days {
        None => "unknown".into(),
        Some(0) => "today".into(),
        Some(1) => "1 day ago".into(),
        Some(d) if d < 60 => format!("{d} days ago"),
        Some(d) if d < 730 => format!("{} months ago", d / 30),
        Some(d) => format!("{:.1} years ago", d as f64 / 365.0),
    }
}

/// Coarse file class used to colour the disk treemap.
pub const CLASS_NAMES: [&str; 9] = ["Other", "Video", "Audio", "Images", "Archives", "Programs", "Code & documents", "Data & models", "Disk images"];

pub fn file_class(ext: &str) -> u8 {
    match ext {
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" => 1,
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" => 2,
        "jpg" | "jpeg" | "png" | "gif" | "heic" | "raw" | "psd" | "tif" | "tiff" | "webp" | "bmp" => 3,
        "zip" | "tar" | "gz" | "tgz" | "7z" | "rar" | "xz" | "bz2" | "zst" => 4,
        "exe" | "dll" | "msi" | "so" | "dylib" | "app" | "deb" | "rpm" | "pkg" | "dmg" | "appimage" | "lib" | "a" | "rlib" | "pdb" | "obj" | "o" => 5,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "java" | "go" | "cs" | "json" | "xml" | "html" | "css" => 6,
        "gguf" | "safetensors" | "ckpt" | "onnx" | "pt" | "pth" | "h5" | "parquet" | "csv" | "jsonl" | "npy" | "npz" | "pkl" | "sqlite" | "sqlite3" | "db" | "bin" | "dat" | "arrow" => 7,
        "iso" | "img" | "vmdk" | "vdi" | "qcow2" | "vhd" | "vhdx" | "wim" => 8,
        _ => 0,
    }
}

/// Show `path` in the OS file manager (selected where the platform supports it).
pub fn reveal_in_file_manager(path: &std::path::Path) {
    use std::process::Command;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let p = path.display().to_string().replace('/', "\\");
        let _ = Command::new("explorer").raw_arg(format!("/select,\"{p}\"")).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg("-R").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
        let _ = Command::new("xdg-open").arg(dir).spawn();
    }
}

/// Space a file really occupies on disk. Sparse, compressed and cloud-placeholder files
/// report a logical length far above their allocation, which would wildly inflate totals.
pub fn disk_size(entry: &std::fs::DirEntry, md: &std::fs::Metadata) -> u64 {
    let len = md.len();
    #[cfg(unix)]
    {
        let _ = entry;
        use std::os::unix::fs::MetadataExt;
        (md.blocks() * 512).min(len)
    }
    #[cfg(windows)]
    {
        // The extra syscall is only worth it for big files, where sparse/compressed ones live.
        if len < 16 * 1024 * 1024 {
            return len;
        }
        allocated_windows(&entry.path()).map_or(len, |a| a.min(len))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = entry;
        len
    }
}

#[cfg(windows)]
fn allocated_windows(path: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    unsafe extern "system" {
        fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut high = 0u32;
    // SAFETY: `wide` is NUL-terminated and outlives the call; `high` is a valid out pointer.
    let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
    if low == u32::MAX && std::io::Error::last_os_error().raw_os_error() != Some(0) {
        return None;
    }
    Some(((high as u64) << 32) | low as u64)
}
