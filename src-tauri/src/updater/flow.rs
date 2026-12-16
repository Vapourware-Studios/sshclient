//! Runs a plan: the plugin's in-place update, the background Homebrew
//! upgrade, or a command handed to the in-app terminal (after downloading
//! and verifying the package when there is one), then watches for the
//! upgrade to land and offers the restart.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::UpdaterExt;

use super::install::{self, HOMEBREW_CASK, Install, PkgKind, SystemProbe, compare_versions};
use super::plan::{Plan, Release, package_file_name};
use super::{
    Pending, UpdaterState, blocking, current_version, lock, open_url, prompt_restart, set_progress,
    status,
};

const POLL_INTERVAL: Duration = Duration::from_secs(4);
/// The user may take a while to press Enter in the terminal.
const POLL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_BREW_DETAIL_LINES: usize = 6;
const UPDATED: &str = "SSH Client has been updated. Restart now to finish?";
const UPDATED_REPO: &str =
    "SSH Client has been updated through your package repository. Restart now to finish?";
const UPDATED_BREW: &str = "SSH Client has been updated via Homebrew. Restart now to finish?";

pub async fn execute(app: &AppHandle, install: &Install, plan: Plan, release: &Release) -> Value {
    match plan {
        Plan::Page => {
            open_url(app, &release.url);
            json!({ "mode": "page" })
        }
        Plan::InApp => run_in_app(app).await,
        Plan::Auto { fallback } => run_brew(app, install, release, fallback).await,
        Plan::Terminal {
            command,
            uses_repository,
            ..
        } => {
            let detail = if uses_repository {
                UPDATED_REPO
            } else {
                UPDATED
            };
            hand_off(app, install, &release.version, command, detail, None)
        }
        Plan::Download { kind, target } => {
            status(app, json!({ "state": "downloading", "percent": 0 }));
            match stage_package(app, kind, target).await {
                Ok((command, dir)) => {
                    hand_off(app, install, &release.version, command, UPDATED, Some(dir))
                }
                Err(message) => {
                    eprintln!("[updater] package download failed: {message}");
                    status(app, json!({ "state": "error", "error": message }));
                    json!({ "error": message })
                }
            }
        }
    }
}

/// Gives the command to the in-app terminal and waits for it to land.
fn hand_off(
    app: &AppHandle,
    install: &Install,
    version: &str,
    command: String,
    detail: &'static str,
    staged: Option<PathBuf>,
) -> Value {
    emit_start(app, version, &command);
    status(app, json!({ "state": "terminal", "version": version }));
    watch_for_upgrade(app, install.clone(), version.to_owned(), detail, staged);
    json!({ "mode": "terminal", "command": command })
}

fn emit_start(app: &AppHandle, version: &str, command: &str) {
    crate::ssh_events::emit(
        app,
        "update:start",
        json!({ "targetVersion": version, "command": command }),
    );
}

/// Polls the package manager until the new version is installed, then
/// offers the restart. A staged package is only removed once it landed.
fn watch_for_upgrade(
    app: &AppHandle,
    install: Install,
    target: String,
    detail: &'static str,
    staged: Option<PathBuf>,
) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let start = Instant::now();
        while start.elapsed() < POLL_TIMEOUT {
            tokio::time::sleep(POLL_INTERVAL).await;
            let probe_install = install.clone();
            let installed =
                blocking(move || install::installed_version(&SystemProbe, &probe_install))
                    .await
                    .flatten();
            if installed.is_some_and(|v| compare_versions(&v, &target).is_ge()) {
                if let Some(dir) = &staged {
                    let _ = std::fs::remove_dir_all(dir);
                }
                prompt_restart(&app, detail).await;
                return;
            }
        }
    });
}

/// Downloads the signed package for `target` through the plugin (which
/// checks its minisign signature) and stages it for the install command.
async fn stage_package(
    app: &AppHandle,
    kind: PkgKind,
    target: String,
) -> Result<(String, PathBuf), String> {
    let updater = app
        .updater_builder()
        .target(target)
        .build()
        .map_err(|e| e.to_string())?;
    let update = updater
        .check()
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Already up to date.")?;
    let bytes = download(app, &update, false).await?;
    let dir = tempfile::Builder::new()
        .prefix("sshclient-update-")
        .tempdir()
        .map_err(|e| e.to_string())?
        .keep();
    let file = dir.join(package_file_name(
        kind,
        &update.version,
        std::env::consts::ARCH,
    ));
    let command = std::fs::write(&file, bytes)
        .map_err(|e| e.to_string())
        .and_then(|()| install::local_install_command(&SystemProbe, kind, &file));
    if command.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    command.map(|c| (c, dir))
}

/// Downloads and verifies, reporting progress on `update:status` (or into
/// the in-place progress mirror).
async fn download(
    app: &AppHandle,
    update: &tauri_plugin_updater::Update,
    in_place: bool,
) -> Result<Vec<u8>, String> {
    let mut received = 0usize;
    let mut last_percent = None;
    let on_chunk = |chunk: usize, total: Option<u64>| {
        received += chunk;
        let Some(total) = total.filter(|t| *t > 0) else {
            return;
        };
        let percent = (received as f64 / total as f64 * 100.0).min(100.0);
        if last_percent != Some(percent as u32) {
            last_percent = Some(percent as u32);
            let progress = json!({ "state": "downloading", "percent": percent });
            if in_place {
                set_progress(app, progress)
            } else {
                status(app, progress)
            }
        }
    };
    update
        .download(on_chunk, || {})
        .await
        .map_err(|e| e.to_string())
}

/// The Settings button for in-place installs: a finished download only
/// needs the restart; anything else starts one.
async fn run_in_app(app: &AppHandle) -> Value {
    if lock(&app.state::<UpdaterState>().pending).is_some() {
        finish(app);
        return json!({ "mode": "restarting" });
    }
    match find_update(app).await {
        Ok(Some(update)) => {
            spawn_download(app, update);
            json!({ "mode": "in-app" })
        }
        Ok(None) => json!({ "error": "Already up to date." }),
        Err(message) => {
            set_progress(app, json!({ "state": "error", "error": message }));
            json!({ "error": message })
        }
    }
}

/// The automatic check for in-place installs.
pub async fn start_in_app(app: &AppHandle) {
    let state = app.state::<UpdaterState>();
    if lock(&state.pending).is_some() || state.downloading.load(Ordering::SeqCst) {
        return;
    }
    set_progress(app, json!({ "state": "checking", "error": null }));
    match find_update(app).await {
        Ok(Some(update)) => spawn_download(app, update),
        Ok(None) => set_progress(app, json!({ "state": "up-to-date", "percent": 0 })),
        Err(message) => {
            eprintln!("[updater] update check failed: {message}");
            set_progress(app, json!({ "state": "error", "error": message }));
        }
    }
}

async fn find_update(app: &AppHandle) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    updater.check().await.map_err(|e| e.to_string())
}

fn spawn_download(app: &AppHandle, update: tauri_plugin_updater::Update) {
    let state = app.state::<UpdaterState>();
    if state.downloading.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let outcome = download_and_apply(&app, update).await;
        app.state::<UpdaterState>()
            .downloading
            .store(false, Ordering::SeqCst);
        if let Err(message) = outcome {
            eprintln!("[updater] update failed: {message}");
            set_progress(&app, json!({ "state": "error", "error": message }));
        }
    });
}

/// Downloads; outside Windows also installs right away (the running app
/// keeps going and the new one starts next launch). Then asks, once per
/// version, for the restart.
async fn download_and_apply(
    app: &AppHandle,
    update: tauri_plugin_updater::Update,
) -> Result<(), String> {
    let version = update.version.clone();
    set_progress(
        app,
        json!({ "state": "downloading", "version": version, "percent": 0 }),
    );
    let bytes = download(app, &update, true).await?;
    if !cfg!(windows) {
        update.install(&bytes).map_err(|e| e.to_string())?;
    }
    *lock(&app.state::<UpdaterState>().pending) = Some(Pending { update, bytes });
    set_progress(
        app,
        json!({ "state": "downloaded", "version": version, "percent": 100 }),
    );
    let state = app.state::<UpdaterState>();
    if lock(&state.prompted).replace(version.clone()).as_deref() == Some(version.as_str()) {
        return Ok(());
    }
    let detail = format!(
        "You're on {}. Restarting finishes the update now; otherwise it installs the next time you quit.",
        current_version(app)
    );
    let buttons = tauri_plugin_dialog::MessageDialogButtons::OkCancelCustom(
        "Restart now".into(),
        "Later".into(),
    );
    let answer = super::ask(
        app,
        format!("SSH Client {version} is ready to install"),
        detail,
        buttons,
    )
    .await;
    if super::confirmed(&answer, "Restart now") {
        finish(app);
    }
    Ok(())
}

/// Restarts into the installed update; on Windows runs the installer,
/// which closes the app.
fn finish(app: &AppHandle) {
    if cfg!(windows) {
        crate::release_on_exit(app);
        super::install_pending_on_exit(app);
    }
    app.request_restart();
}

/// Homebrew installs into /Applications as the user, so the app runs brew
/// itself. `brew update` first so the tap knows the release; `--greedy`
/// because a plain upgrade silently skips casks that update themselves.
async fn run_brew(
    app: &AppHandle,
    install: &Install,
    release: &Release,
    fallback: String,
) -> Value {
    let Install::Homebrew { brew } = install else {
        return json!({ "error": "No update command is available for this install." });
    };
    status(
        app,
        json!({ "state": "installing", "version": release.version, "percent": 0 }),
    );
    let brew_bin = brew.clone();
    let (output, installed) = blocking(move || brew_upgrade(&brew_bin))
        .await
        .unwrap_or_default();
    // brew can exit 0 without installing anything, so the installed
    // version decides, not the exit code.
    if let Some(version) = installed.filter(|v| compare_versions(v, &release.version).is_ge()) {
        status(
            app,
            json!({ "state": "downloaded", "version": version, "percent": 100 }),
        );
        prompt_restart(app, UPDATED_BREW).await;
        return json!({ "mode": "installed", "version": version });
    }
    brew_fallback(app, install, release, fallback, output)
}

/// Whatever brew could not do, the user can still finish by hand: the
/// same command goes to the terminal, with brew's last words as a warning.
fn brew_fallback(
    app: &AppHandle,
    install: &Install,
    release: &Release,
    fallback: String,
    output: String,
) -> Value {
    let detail = if output.is_empty() {
        "Homebrew did not install the new version.".to_owned()
    } else {
        output
    };
    eprintln!("[updater] brew upgrade failed: {detail}");
    status(app, json!({ "state": "error", "error": detail }));
    let lines: Vec<&str> = detail.lines().collect();
    let warning = lines[lines.len().saturating_sub(MAX_BREW_DETAIL_LINES)..].join("\n");
    status(
        app,
        json!({ "state": "terminal", "version": release.version }),
    );
    emit_start(app, &release.version, &fallback);
    watch_for_upgrade(
        app,
        install.clone(),
        release.version.clone(),
        UPDATED_BREW,
        None,
    );
    json!({ "mode": "terminal", "command": fallback, "warning": warning })
}

/// Runs the upgrade; returns brew's output and the version now installed.
fn brew_upgrade(brew: &Path) -> (String, Option<String>) {
    let run = |args: &[&str]| {
        std::process::Command::new(brew)
            .args(args)
            .env("HOMEBREW_NO_ENV_HINTS", "1")
            .output()
            .map(|o| {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
                .trim()
                .to_owned()
            })
            .unwrap_or_else(|e| e.to_string())
    };
    // A stale tap only matters if the upgrade then fails.
    run(&["update", "--quiet"]);
    let output = run(&["upgrade", "--greedy", "--cask", HOMEBREW_CASK]);
    (output, install::brew_version(&SystemProbe, brew))
}
