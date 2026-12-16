//! What every command shares: the vault, the SSH manager, pending prompts
//! and the local and serial terminals.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cloud::{ShareService, SyncService};
use serde_json::{Value, json};
use ssh_core::SshManager;
use vault::Vault;

use crate::feedback::FeedbackPrompt;
use crate::local_term::LocalTerms;
use crate::prompts::Prompts;
use crate::serial::SerialSessions;

pub type SharedVault = Arc<Mutex<Vault>>;

pub struct AppState {
    pub vault: SharedVault,
    pub ssh: SshManager,
    pub prompts: Arc<Prompts>,
    pub local: LocalTerms,
    pub serial: SerialSessions,
    pub sync: SyncService,
    pub share: ShareService,
    pub feedback: Arc<FeedbackPrompt>,
    pub data_dir: PathBuf,
}

impl AppState {
    /// Passes a mutation's reply through, scheduling a sync when it worked,
    /// as main.js did after every change to synced records.
    pub fn changed(&self, reply: Value) -> Value {
        if reply.get("error").is_none() {
            self.sync.schedule_sync();
        }
        reply
    }
}

pub fn lock_vault(vault: &SharedVault) -> MutexGuard<'_, Vault> {
    vault.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `work` against the vault off the async runtime: scrypt and SQLite
/// both block.
pub async fn with_vault<T, F>(vault: &SharedVault, work: F) -> Result<T, String>
where
    F: FnOnce(&mut Vault) -> T + Send + 'static,
    T: Send + 'static,
{
    let vault = vault.clone();
    tauri::async_runtime::spawn_blocking(move || work(&mut lock_vault(&vault)))
        .await
        .map_err(|err| format!("vault task failed: {err}"))
}

/// The `{ error }` reply the Electron handlers returned instead of throwing.
pub fn error_reply(message: impl std::fmt::Display) -> Value {
    json!({ "error": message.to_string() })
}

/// `{ [field]: value }` on success, `{ error }` on failure.
pub fn reply<T: serde::Serialize, E: std::fmt::Display>(
    field: &str,
    result: Result<T, E>,
) -> Value {
    match result {
        Ok(value) => {
            let mut out = serde_json::Map::new();
            out.insert(field.to_owned(), json!(value));
            Value::Object(out)
        }
        Err(err) => error_reply(err),
    }
}

/// `{}` on success, `{ error }` on failure.
pub fn empty_reply<E: std::fmt::Display>(result: Result<(), E>) -> Value {
    match result {
        Ok(()) => json!({}),
        Err(err) => error_reply(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_match_the_electron_shapes() {
        assert_eq!(
            reply("hosts", Ok::<_, String>(vec![1])),
            json!({ "hosts": [1] })
        );
        assert_eq!(
            reply::<Vec<i32>, _>("hosts", Err("Vault is locked")),
            json!({ "error": "Vault is locked" })
        );
        assert_eq!(empty_reply(Ok::<(), String>(())), json!({}));
        assert_eq!(empty_reply(Err("nope")), json!({ "error": "nope" }));
    }
}
