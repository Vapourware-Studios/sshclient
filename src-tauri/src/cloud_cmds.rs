//! `account:*` and `share:*`: account sync and terminal sharing from the
//! `cloud` crate, wired to the renderer, the terminals and `sshclient://`
//! links.

use std::sync::{Arc, OnceLock};

use cloud::sync::Notify;
use cloud::{HttpTransport, ShareService, SyncHooks, SyncService, TerminalWriter, Transport, Urls};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokio::sync::mpsc;

use crate::local_term::Sink;
use crate::ssh_events::emit;
use crate::state::{AppState, SharedVault, error_reply};

const API_URL_VAR: &str = "SSHCLIENT_API_URL";
const CONNECT_URL_VAR: &str = "SSHCLIENT_CONNECT_URL";
const DEFAULT_API_URL: &str = "https://api.sshclient.vapourware-studios.net";
const DEFAULT_CONNECT_URL: &str = "https://sshclient.vapourware-studios.net";
const DEEP_LINK_SCHEME: &str = "sshclient";

fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

fn device_name() -> String {
    hostname::get()
        .ok()
        .and_then(|name| name.into_string().ok())
        .unwrap_or_default()
}

/// Keystrokes a viewer sent, written to the owner's terminal in order.
fn terminal_writer<R: Runtime>(app: AppHandle<R>) -> TerminalWriter {
    let (sender, mut receiver) = mpsc::unbounded_channel::<(String, String, String)>();
    tauri::async_runtime::spawn(async move {
        while let Some((kind, session, data)) = receiver.recv().await {
            let Some(state) = app.try_state::<AppState>() else {
                continue;
            };
            match kind.as_str() {
                "local" => state.local.write(&session, &data),
                "serial" => state.serial.write(&session, &data),
                _ => state.ssh.write(&session, data.as_bytes()).await,
            }
        }
    });
    Arc::new(move |kind, session, data| {
        let _ = sender.send((kind.to_owned(), session.to_owned(), data.to_owned()));
    })
}

/// Builds the sync and share services. A share link that arrived before
/// sign-in waits for `account:changed`, so sync's events reach share too.
pub fn build<R: Runtime>(
    app: &AppHandle<R>,
    vault: SharedVault,
    transport: Arc<dyn Transport>,
) -> (SyncService, ShareService) {
    let runtime = tauri::async_runtime::handle().inner().clone();
    let share_slot: Arc<OnceLock<ShareService>> = Arc::new(OnceLock::new());

    let emitter = app.clone();
    let broadcast: Notify = Arc::new(move |channel, payload| {
        if let Err(err) = emitter.emit(channel, payload) {
            eprintln!("[cloud] could not send {channel}: {err}");
        }
    });
    let slot = share_slot.clone();
    let sync_broadcast = broadcast.clone();
    let sync_notify: Notify = Arc::new(move |channel, payload| {
        sync_broadcast(channel, payload);
        if channel == "account:changed"
            && let Some(share) = slot.get()
        {
            share.on_account_changed();
        }
    });
    let opener = app.clone();
    let hooks = SyncHooks {
        notify: sync_notify,
        open_url: Arc::new(move |url| {
            use tauri_plugin_opener::OpenerExt;
            if let Err(err) = opener.opener().open_url(url, None::<&str>) {
                eprintln!("[account] could not open the browser: {err}");
            }
        }),
        device_name: device_name(),
    };
    let defaults = Urls {
        api_url: env_or(API_URL_VAR, DEFAULT_API_URL),
        connect_url: env_or(CONNECT_URL_VAR, DEFAULT_CONNECT_URL),
    };
    let sync = SyncService::new(vault, transport, hooks, defaults, runtime.clone());
    let share = ShareService::new(
        sync.clone(),
        broadcast,
        terminal_writer(app.clone()),
        runtime,
    );
    let _ = share_slot.set(share.clone());
    (sync, share)
}

pub fn http_transport() -> Result<Arc<dyn Transport>, String> {
    Ok(Arc::new(HttpTransport::new()?))
}

/// A terminal's events, also fed to its share (if it has one).
pub fn share_sink(app: AppHandle, share: ShareService) -> Sink {
    Arc::new(move |event, payload| {
        let session = payload
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(session) = &session {
            if event.ends_with(":data")
                && let Some(data) = payload.get("data").and_then(Value::as_str)
            {
                share.publish_output(session, data);
            } else if event.ends_with(":closed") {
                // Viewers first: they are the ones waiting on the network.
                share.on_session_closed(session);
            }
        }
        emit(&app, event, payload);
    })
}

/// Routes an `sshclient://` link on its parsed host: `join` is a share
/// invite, anything else belongs to sign-in.
pub fn route_deep_link<R: Runtime>(app: &AppHandle<R>, raw: &str) {
    let Ok(url) = url::Url::parse(raw) else {
        return;
    };
    if url.scheme() != DEEP_LINK_SCHEME {
        return;
    }
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if url.host_str() == Some("join") {
        state.share.handle_join_link(raw);
    } else {
        let sync = state.sync.clone();
        let raw = raw.to_owned();
        tauri::async_runtime::spawn(async move { sync.handle_deep_link(&raw).await });
    }
}

fn ok_or_error(result: Result<(), String>) -> Value {
    match result {
        Ok(()) => json!({ "ok": true }),
        Err(err) => error_reply(err),
    }
}

// --- account ----------------------------------------------------------------

#[tauri::command]
pub fn account_status(state: State<'_, AppState>) -> Value {
    state.sync.status()
}

#[tauri::command]
pub fn account_sign_in(state: State<'_, AppState>) -> Value {
    ok_or_error(state.sync.start_sign_in())
}

#[tauri::command]
pub async fn account_complete_crypto(
    state: State<'_, AppState>,
    password: Option<String>,
) -> Result<Value, ()> {
    let password = password.unwrap_or_default();
    Ok(ok_or_error(
        state.sync.complete_crypto_with_password(password).await,
    ))
}

#[tauri::command]
pub async fn account_sign_out(state: State<'_, AppState>) -> Result<Value, ()> {
    Ok(ok_or_error(state.sync.sign_out().await))
}

#[tauri::command]
pub async fn account_sync_now(state: State<'_, AppState>) -> Result<Value, ()> {
    Ok(state.sync.sync_now().await)
}

#[tauri::command]
pub fn account_set_urls(state: State<'_, AppState>, urls: Option<Value>) -> Value {
    match state.sync.set_urls(&urls.unwrap_or_else(|| json!({}))) {
        Ok(status) => status,
        Err(err) => error_reply(err),
    }
}

// --- share ------------------------------------------------------------------

#[tauri::command]
pub async fn share_start(
    state: State<'_, AppState>,
    session_id: String,
    kind: Option<String>,
) -> Result<Value, ()> {
    let kind = kind.unwrap_or_else(|| "ssh".into());
    Ok(match state.share.start_share(session_id, kind).await {
        Ok(owner) => owner,
        Err(err) => error_reply(err),
    })
}

#[tauri::command]
pub async fn share_stop(state: State<'_, AppState>, session_id: String) -> Result<Value, ()> {
    Ok(state.share.stop_share(&session_id).await)
}

#[tauri::command]
pub fn share_list(state: State<'_, AppState>) -> Value {
    state.share.list()
}

#[tauri::command]
pub fn share_grant(state: State<'_, AppState>, session_id: String, member_id: i64) {
    state.share.grant_control(&session_id, member_id);
}

#[tauri::command]
pub fn share_revoke(state: State<'_, AppState>, session_id: String) {
    state.share.revoke_control(&session_id);
}

#[tauri::command]
pub fn share_kick(state: State<'_, AppState>, session_id: String, member_id: i64) {
    state.share.kick(&session_id, member_id);
}

/// A cold-start link is parsed before the renderer listens, so it asks.
#[tauri::command]
pub fn share_check_invite(state: State<'_, AppState>) {
    state.share.offer_pending_join();
}

#[tauri::command]
pub fn share_accept_invite(state: State<'_, AppState>, share_id: String) -> Value {
    state.share.accept_invite(&share_id)
}

#[tauri::command]
pub fn share_decline_invite(state: State<'_, AppState>) -> Value {
    state.share.decline_invite()
}

#[tauri::command]
pub fn share_leave(state: State<'_, AppState>, share_id: String) -> Value {
    state.share.leave_share(&share_id)
}

#[tauri::command]
pub fn share_attach(state: State<'_, AppState>, share_id: String) -> Value {
    state.share.viewer_attach(&share_id)
}

#[tauri::command]
pub fn share_request_control(state: State<'_, AppState>, share_id: String) {
    state.share.request_control(&share_id);
}

#[tauri::command]
pub fn share_release_control(state: State<'_, AppState>, share_id: String) {
    state.share.release_control(&share_id);
}

#[tauri::command]
pub fn share_input(state: State<'_, AppState>, share_id: String, data: String) {
    state.share.send_input(&share_id, &data);
}
