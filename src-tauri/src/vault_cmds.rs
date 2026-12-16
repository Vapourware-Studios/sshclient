//! `vault:*`, `hosts:*`, `knownHosts:*`, `snippets:*` and `history:*`:
//! the vault handlers from main.js, with the same reply shapes.

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::state::SharedVault;

use crate::state::{AppState, error_reply, reply, with_vault};

#[tauri::command]
pub async fn vault_status(state: State<'_, AppState>) -> Result<Value, String> {
    with_vault(&state.vault, |vault| match vault.exists() {
        Ok(exists) => json!({ "exists": exists, "unlocked": vault.is_unlocked() }),
        Err(err) => error_reply(err),
    })
    .await
}

#[tauri::command]
pub async fn vault_setup(
    app: AppHandle,
    state: State<'_, AppState>,
    master_password: String,
) -> Result<Value, String> {
    let reply = with_vault(&state.vault, move |vault| {
        ok_reply(vault.setup(&master_password))
    })
    .await?;
    Ok(unlocked(&app, &state, reply))
}

#[tauri::command]
pub async fn vault_unlock(
    app: AppHandle,
    state: State<'_, AppState>,
    master_password: String,
) -> Result<Value, String> {
    let reply = with_vault(&state.vault, move |vault| {
        ok_reply(vault.unlock(&master_password))
    })
    .await?;
    Ok(unlocked(&app, &state, reply))
}

/// Starts background sync, offers any held share invite and starts the
/// update check.
fn unlocked(app: &AppHandle, state: &AppState, reply: Value) -> Value {
    if reply.get("error").is_none() {
        state.sync.on_vault_unlocked();
        state.share.on_vault_unlocked();
        crate::updater::init(app);
    }
    reply
}

/// Locking up locks others out too: shares end here, or they would keep
/// streaming to people the user just walked away from.
#[tauri::command]
pub async fn vault_lock(state: State<'_, AppState>) -> Result<Value, String> {
    state.sync.on_vault_locked();
    state.share.on_vault_locked();
    with_vault(&state.vault, |vault| {
        vault.lock();
        json!({ "ok": true })
    })
    .await
}

#[tauri::command]
pub async fn vault_change_password(
    state: State<'_, AppState>,
    current_password: String,
    new_password: String,
) -> Result<Value, String> {
    // Re-wraps the sync key on the server first when an account is linked.
    Ok(
        match state
            .sync
            .change_master_password(current_password, new_password)
            .await
        {
            Ok(()) => json!({ "ok": true }),
            Err(err) => error_reply(err),
        },
    )
}

fn ok_reply(result: vault::Result<()>) -> Value {
    match result {
        Ok(()) => json!({ "ok": true }),
        Err(err) => error_reply(err),
    }
}

#[tauri::command]
pub async fn hosts_list(state: State<'_, AppState>) -> Result<Value, String> {
    with_vault(&state.vault, |vault| reply("hosts", vault.list_hosts())).await
}

#[tauri::command]
pub async fn hosts_save(state: State<'_, AppState>, host: Value) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("hosts", vault.save_host(&host))
    })
    .await
    .map(|reply| state.changed(reply))
}

#[tauri::command]
pub async fn hosts_duplicate(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("hosts", vault.duplicate_host(&id))
    })
    .await
    .map(|reply| state.changed(reply))
}

#[tauri::command]
pub async fn hosts_delete(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("hosts", vault.delete_host(&id))
    })
    .await
    .map(|reply| state.changed(reply))
}

/// Saves `host` and tells the renderer the list changed. Used when a
/// connection stamps `lastConnectedAt` or the detected OS icon.
pub fn update_host_and_notify<R: Runtime>(app: &AppHandle<R>, vault: &SharedVault, host: Value) {
    let vault = vault.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let hosts = with_vault(&vault, move |vault| vault.save_host(&host)).await;
        match hosts {
            Ok(Ok(hosts)) => {
                if let Err(err) = app.emit("hosts:changed", json!({ "hosts": hosts })) {
                    eprintln!("[vault] could not send hosts:changed: {err}");
                }
            }
            Ok(Err(err)) => eprintln!("[vault] could not update host: {err}"),
            Err(err) => eprintln!("[vault] {err}"),
        }
    });
}

#[tauri::command]
pub async fn known_hosts_list(state: State<'_, AppState>) -> Result<Value, String> {
    with_vault(&state.vault, |vault| {
        reply("knownHosts", vault.list_known_hosts())
    })
    .await
}

#[tauri::command]
pub async fn known_hosts_delete(
    state: State<'_, AppState>,
    host: String,
    port: u16,
) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("knownHosts", vault.delete_known_host(&host, port))
    })
    .await
}

#[tauri::command]
pub async fn snippets_list(state: State<'_, AppState>) -> Result<Value, String> {
    with_vault(&state.vault, |vault| {
        reply("snippets", vault.list_snippets())
    })
    .await
}

#[tauri::command]
pub async fn snippets_save(state: State<'_, AppState>, snippet: Value) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("snippets", vault.save_snippet(&snippet))
    })
    .await
    .map(|reply| state.changed(reply))
}

#[tauri::command]
pub async fn snippets_delete(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("snippets", vault.delete_snippet(&id))
    })
    .await
    .map(|reply| state.changed(reply))
}

#[tauri::command]
pub async fn history_list(state: State<'_, AppState>) -> Result<Value, String> {
    with_vault(&state.vault, |vault| {
        reply("history", vault.list_session_history())
    })
    .await
}

#[tauri::command]
pub async fn history_delete(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("history", vault.delete_session_history(&id))
    })
    .await
    .map(|reply| state.changed(reply))
}
