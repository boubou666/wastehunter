//! Self-updater based on GitHub Releases.
//!
//! Release assets must contain the target triple in their name (e.g.
//! `wastehunter-v0.2.0-x86_64-pc-windows-msvc.zip`) and hold the `wastehunter`
//! binary at the archive root. The release workflow in `.github/workflows` does this.

use std::sync::{Arc, Mutex};

pub const OWNER: &str = "boubou666";
pub const REPO: &str = "wastehunter";
pub const BIN: &str = "wastehunter";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(String),
    Installing,
    /// Installed; restart required.
    Installed(String),
    Error(String),
}

pub type Shared = Arc<Mutex<UpdateState>>;

fn set(s: &Shared, v: UpdateState) {
    *s.lock().unwrap() = v;
}

/// Look for a newer release in the background.
pub fn check_async(state: Shared, ctx: egui::Context) {
    set(&state, UpdateState::Checking);
    std::thread::spawn(move || {
        let result = (|| -> Result<Option<String>, String> {
            let releases = self_update::backends::github::ReleaseList::configure()
                .repo_owner(OWNER)
                .repo_name(REPO)
                .build()
                .map_err(|e| e.to_string())?
                .fetch()
                .map_err(|e| e.to_string())?;
            let latest = releases
                .all()
                .iter()
                .map(|r| r.version().to_string())
                .find(|v| self_update::version::bump_is_greater(CURRENT, v).unwrap_or(false));
            Ok(latest)
        })();
        set(
            &state,
            match result {
                Ok(Some(v)) => UpdateState::Available(v),
                Ok(None) => UpdateState::UpToDate,
                Err(e) => UpdateState::Error(e),
            },
        );
        ctx.request_repaint();
    });
}

/// Download and replace the running executable in the background.
pub fn install_async(state: Shared, ctx: egui::Context) {
    set(&state, UpdateState::Installing);
    std::thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let status = self_update::backends::github::Update::configure()
                .repo_owner(OWNER)
                .repo_name(REPO)
                .bin_name(BIN)
                .show_download_progress(false)
                .show_output(false)
                .no_confirm(true)
                .current_version(CURRENT)
                .build()
                .map_err(|e| e.to_string())?
                .update()
                .map_err(|e| e.to_string())?;
            Ok(status.version().to_string())
        })();
        set(
            &state,
            match result {
                Ok(v) => UpdateState::Installed(v),
                Err(e) => UpdateState::Error(e),
            },
        );
        ctx.request_repaint();
    });
}
