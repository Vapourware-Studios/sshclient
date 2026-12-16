//! `termius:preview`: what the Termius import dialog offers. The reading
//! and decrypting is in `crates/termius`; this only moves it off the async
//! runtime (it shells out to the keychain and reads files) and keeps the
//! Electron reply shape.

use serde_json::Value;

use crate::state::error_reply;

#[tauri::command]
pub async fn termius_preview() -> Result<Value, String> {
    let result = tauri::async_runtime::spawn_blocking(termius::preview_termius_import)
        .await
        .map_err(|err| format!("termius import task failed: {err}"))?;
    Ok(result.unwrap_or_else(error_reply))
}
