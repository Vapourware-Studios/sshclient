//! Where the vault lives. The Tauri build keeps its own folder (the app's
//! data dir, named after its bundle identifier), apart from the Electron
//! build's, until the migration release moves data across.
//! `SSHCLIENT_DATA_DIR` points it elsewhere, e.g. at a copy for testing.

use std::path::PathBuf;

use tauri::{AppHandle, Manager, Runtime};

const OVERRIDE_VAR: &str = "SSHCLIENT_DATA_DIR";

pub fn resolve<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = match std::env::var_os(OVERRIDE_VAR).filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => app.path().app_data_dir()?,
    };
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
