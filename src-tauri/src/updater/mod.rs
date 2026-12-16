//! `update:*`: the port of updater.js. Self-contained installs (macOS app,
//! Windows installer, AppImage) are updated in place by
//! tauri-plugin-updater, which checks the minisign signature against the
//! public key in tauri.conf.json. Installs a package manager owns are
//! handed back to that package manager. Same replies, events and dialogs
//! as the Electron build.

mod flow;
mod install;
mod plan;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use cloud::api::{ApiRequest, Method};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{MessageDialogButtons, MessageDialogResult};
use tauri_plugin_opener::OpenerExt;

use crate::feedback::FeedbackState;
use crate::ssh_events::emit;
use install::Install;
use plan::{Plan, Release};

/// An app left open for days still hears about new releases.
const RECHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const NOT_PACKAGED: &str = "Updates only apply to a packaged build.";
const UNREACHABLE: &str = "Could not reach GitHub to check for updates.";

/// An in-place update that finished downloading (and, outside Windows,
/// is already installed and only needs the restart).
struct Pending {
    update: tauri_plugin_updater::Update,
    bytes: Vec<u8>,
}

/// What the updater remembers between calls.
pub struct UpdaterState {
    /// Mirrors the in-place download, so a Settings panel opened halfway
    /// through can show where it got to.
    progress: Mutex<Value>,
    pending: Mutex<Option<Pending>>,
    downloading: AtomicBool,
    /// A release is offered once per run, and a restart asked for once per version.
    offered: Mutex<Option<String>>,
    prompted: Mutex<Option<String>>,
    started: AtomicBool,
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            progress: Mutex::new(
                json!({ "state": "idle", "version": null, "percent": 0, "error": null }),
            ),
            pending: Mutex::default(),
            downloading: AtomicBool::new(false),
            offered: Mutex::default(),
            prompted: Mutex::default(),
            started: AtomicBool::new(false),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn packaged() -> bool {
    !tauri::is_dev()
}

fn current_version(app: &AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Merges `patch` into the in-place progress and sends it on `update:status`.
fn set_progress(app: &AppHandle, patch: Value) {
    let state = app.state::<UpdaterState>();
    let mut progress = lock(&state.progress);
    if let (Some(out), Value::Object(fields)) = (progress.as_object_mut(), patch) {
        out.extend(fields);
    }
    emit(app, "update:status", progress.clone());
}

fn status(app: &AppHandle, payload: Value) {
    emit(app, "update:status", payload);
}

async fn describe() -> Install {
    let exe = tauri::utils::platform::current_exe().unwrap_or_default();
    blocking(move || install::describe_install(std::env::consts::OS, &install::SystemProbe, &exe))
        .await
        .unwrap_or(Install::Manual)
}

async fn plan_for(install: &Install, release: &Release) -> Plan {
    let (install, release) = (install.clone(), release.clone());
    blocking(move || {
        plan::build_plan(
            &install,
            &release,
            std::env::consts::ARCH,
            &install::SystemProbe,
        )
    })
    .await
    .unwrap_or(Plan::Page)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tauri::async_runtime::spawn_blocking(work).await.ok()
}

async fn fetch_release(app: &AppHandle) -> Option<Release> {
    let transport = app.state::<FeedbackState>().transport.clone();
    let request = ApiRequest {
        method: Method::Get,
        url: plan::MANIFEST_URL.into(),
        token: None,
        body: None,
    };
    let reply = transport.send(request).await.ok()?;
    (reply.status == 200)
        .then(|| plan::parse_manifest(&reply.json))
        .flatten()
}

fn open_url(app: &AppHandle, url: &str) {
    if let Err(err) = app.opener().open_url(url, None::<&str>) {
        eprintln!("[updater] could not open {url}: {err}");
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Everything the Settings panel shows. Safe in a dev build: it reports
/// that updating is off.
async fn check(app: &AppHandle) -> Value {
    let current = current_version(app);
    let install = describe().await;
    let progress = install
        .in_place()
        .then(|| lock(&app.state::<UpdaterState>().progress).clone());
    let mut reply = json!({
        "currentVersion": current, "channel": install.channel(), "channelLabel": install.label(),
        "packaged": packaged(), "checkedAt": now_ms(), "progress": progress,
    });
    let Some(release) = fetch_release(app).await else {
        reply["error"] = json!(UNREACHABLE);
        return reply;
    };
    let has_update = plan::is_newer(&release, &current);
    let plan = if has_update {
        Some(plan_for(&install, &release).await)
    } else {
        None
    };
    let fields = json!({
        "hasUpdate": has_update, "latestVersion": release.version, "releaseName": release.name,
        "releaseUrl": release.url, "publishedAt": release.published_at, "notes": release.notes,
        // 'page' means the app cannot do it for you, so the button says so.
        "action": plan.as_ref().map(Plan::kind), "needsRoot": plan.as_ref().is_some_and(Plan::needs_root),
    });
    if let (Some(out), Value::Object(fields)) = (reply.as_object_mut(), fields) {
        out.extend(fields);
    }
    reply
}

async fn install_update(app: &AppHandle) -> Value {
    if !packaged() {
        return json!({ "error": NOT_PACKAGED });
    }
    let install = describe().await;
    let Some(release) = fetch_release(app).await else {
        return json!({ "error": UNREACHABLE });
    };
    if !plan::is_newer(&release, &current_version(app)) {
        return json!({ "error": "Already up to date." });
    }
    let plan = plan_for(&install, &release).await;
    flow::execute(app, &install, plan, &release).await
}

#[tauri::command]
pub async fn update_check(app: AppHandle) -> Result<Value, String> {
    Ok(check(&app).await)
}

#[tauri::command]
pub async fn update_install(app: AppHandle) -> Result<Value, String> {
    Ok(install_update(&app).await)
}

#[tauri::command]
pub async fn update_open_release_page(app: AppHandle) -> Result<Value, String> {
    let url = fetch_release(&app)
        .await
        .map_or_else(|| format!("{}/releases", plan::REPO_URL), |r| r.url);
    open_url(&app, &url);
    Ok(json!({}))
}

/// Starts the automatic check once the vault is unlocked, then repeats it
/// every six hours. Only in a packaged build, and only once.
pub fn init(app: &AppHandle) {
    let state = app.state::<UpdaterState>();
    if !packaged() || state.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            auto_check(&app).await;
            tokio::time::sleep(RECHECK_INTERVAL).await;
        }
    });
}

async fn auto_check(app: &AppHandle) {
    let install = describe().await;
    // The plugin downloads in the background and asks for the restart.
    if install.in_place() {
        flow::start_in_app(app).await;
        return;
    }
    let Some(release) = fetch_release(app).await else {
        return;
    };
    if !plan::is_newer(&release, &current_version(app)) || !first_offer(app, &release.version) {
        return;
    }
    let plan = plan_for(&install, &release).await;
    if plan == Plan::Page {
        offer_download_page(app, &release).await;
        return;
    }
    let detail = plan.prompt_detail(&current_version(app));
    let buttons = MessageDialogButtons::YesNoCancelCustom(
        "Update now".into(),
        "Open download page".into(),
        "Later".into(),
    );
    match ask(
        app,
        format!("SSH Client {} is available", release.version),
        detail,
        buttons,
    )
    .await
    {
        MessageDialogResult::Custom(label) if label == "Open download page" => {
            open_url(app, &release.url)
        }
        MessageDialogResult::Custom(label) if label == "Update now" => {
            let result = flow::execute(app, &install, plan, &release).await;
            if result.get("error").is_some() {
                offer_download_page(app, &release).await;
            }
        }
        _ => {}
    }
}

/// Somebody who said "Later" is not asked again every six hours.
fn first_offer(app: &AppHandle, version: &str) -> bool {
    let state = app.state::<UpdaterState>();
    let previous = lock(&state.offered).replace(version.to_owned());
    previous.as_deref() != Some(version)
}

/// For installs nothing can upgrade automatically: point at the release.
async fn offer_download_page(app: &AppHandle, release: &Release) {
    let buttons = MessageDialogButtons::OkCancelCustom("Open download page".into(), "Later".into());
    let detail = format!("You're on {}.", current_version(app));
    let answer = ask(
        app,
        format!("SSH Client {} is available", release.version),
        detail,
        buttons,
    )
    .await;
    if confirmed(&answer, "Open download page") {
        open_url(app, &release.url);
    }
}

/// Whether the first button (`label`) was pressed.
fn confirmed(result: &MessageDialogResult, label: &str) -> bool {
    match result {
        MessageDialogResult::Ok | MessageDialogResult::Yes => true,
        MessageDialogResult::Custom(pressed) => pressed == label,
        _ => false,
    }
}

/// Shows a dialog off the main thread and waits for the answer.
async fn ask(
    app: &AppHandle,
    title: String,
    detail: String,
    buttons: MessageDialogButtons,
) -> MessageDialogResult {
    let dialog = crate::dialogs::message(app, detail)
        .title(title)
        .buttons(buttons);
    blocking(move || dialog.blocking_show_with_result())
        .await
        .unwrap_or_default()
}

/// Offers the restart that picks up an update a package manager installed.
async fn prompt_restart(app: &AppHandle, detail: &str) {
    let buttons = MessageDialogButtons::OkCancelCustom("Restart now".into(), "Later".into());
    if confirmed(
        &ask(app, "Update installed".into(), detail.into(), buttons).await,
        "Restart now",
    ) {
        app.request_restart();
    }
}

/// A downloaded in-place update on Windows installs when the app quits,
/// as electron-updater's `autoInstallOnAppQuit` did.
pub fn install_pending_on_exit<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let Some(state) = app.try_state::<UpdaterState>() else {
        return;
    };
    if cfg!(windows)
        && let Some(pending) = lock(&state.pending).take()
        && let Err(err) = pending.update.install(&pending.bytes)
    {
        eprintln!("[updater] could not install the downloaded update: {err}");
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use minisign_verify::{PublicKey, Signature};

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn decode(b64: &[u8]) -> String {
        String::from_utf8(STANDARD.decode(b64.trim_ascii()).unwrap()).unwrap()
    }

    /// The fixture was signed with the release key (`tauri signer sign`);
    /// if the key in tauri.conf.json changes, re-sign it with the new one.
    #[test]
    fn the_configured_public_key_verifies_release_signatures() {
        let conf: serde_json::Value =
            serde_json::from_slice(&fixture("../../tauri.conf.json")).unwrap();
        let pubkey = conf["plugins"]["updater"]["pubkey"].as_str().unwrap();
        let key = PublicKey::decode(&decode(pubkey.as_bytes())).unwrap();
        let signature = Signature::decode(&decode(&fixture("updater-demo.bin.sig"))).unwrap();
        let data = fixture("updater-demo.bin");
        key.verify(&data, &signature, true).unwrap();
        assert!(key.verify(b"tampered", &signature, true).is_err());
        assert_eq!(
            conf["plugins"]["updater"]["endpoints"][0],
            super::plan::MANIFEST_URL
        );
        assert_eq!(conf["bundle"]["createUpdaterArtifacts"], true);
        // The plugin refuses to start on a config it cannot read.
        let parsed: tauri_plugin_updater::Config =
            serde_json::from_value(conf["plugins"]["updater"].clone()).unwrap();
        assert!(
            parsed.require_signed_version,
            "a tampered manifest cannot pair a new version with an old build"
        );
    }
}
