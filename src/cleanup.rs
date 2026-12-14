//! Deletion with safety rails.

use std::fs;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Move to the OS trash / recycle bin (recoverable, but space is only freed once emptied).
    Trash,
    /// Delete immediately and irreversibly.
    Permanent,
}

/// Paths we refuse to delete no matter what: filesystem roots, the home directory and its ancestors.
pub fn is_protected(path: &Path) -> bool {
    let normal = path
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .count();
    if normal < 2 {
        return true;
    }
    if let Some(home) = dirs::home_dir() {
        if path == home || home.starts_with(path) {
            return true;
        }
    }
    false
}

pub fn delete(path: &Path, mode: Mode) -> Result<(), String> {
    if is_protected(path) {
        return Err("protected path".into());
    }
    let md = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if md.file_type().is_symlink() {
        return Err("refusing to delete a symlink".into());
    }
    match mode {
        Mode::Trash => trash::delete(path).map_err(|e| e.to_string()),
        Mode::Permanent => {
            if md.is_dir() {
                fs::remove_dir_all(path).map_err(|e| e.to_string())
            } else {
                fs::remove_file(path).map_err(|e| e.to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_roots_and_home() {
        assert!(is_protected(Path::new("/")));
        assert!(is_protected(Path::new("C:\\")));
        assert!(is_protected(Path::new("/home")));
        if let Some(h) = dirs::home_dir() {
            assert!(is_protected(&h));
            assert!(!is_protected(&h.join("some").join("project").join("node_modules")));
        }
    }

    #[test]
    fn permanent_delete_works() {
        let d = std::env::temp_dir().join(format!("wh_del_{}", std::process::id())).join("x");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("f"), "hi").unwrap();
        delete(&d, Mode::Permanent).unwrap();
        assert!(!d.exists());
        let _ = fs::remove_dir_all(d.parent().unwrap());
    }
}
