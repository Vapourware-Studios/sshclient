//! How ssh-core talks to the renderer and the vault: every session event
//! becomes the `ssh:*` event the Electron build sent, trusted host keys live
//! in the vault, and host-key / password questions wait in [`Prompts`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::Serialize;
use serde_json::{Map, Value, json};
use ssh_core::events::{
    BoxFuture, CloseInfo, HostKeyPrompt, KnownHosts, LogLevel, PasswordPrompt, Recording,
    SessionEvents, Stage,
};
use ssh_core::net_hint::LocalNetworkStatus;
use tauri::{AppHandle, Emitter};

use crate::feedback::{self, FeedbackPrompt};
use crate::prompts::Prompts;
use crate::state::{SharedVault, lock_vault, with_vault};
use crate::vault_cmds::update_host_and_notify;

/// `{ sessionId, ...payload }` without the fields that are `null`, as the
/// JavaScript objects left them out.
pub fn session_payload(session: &str, payload: impl Serialize) -> Value {
    let mut out = Map::new();
    out.insert("sessionId".into(), json!(session));
    if let Ok(Value::Object(fields)) = serde_json::to_value(payload) {
        out.extend(fields.into_iter().filter(|(_, value)| !value.is_null()));
    }
    Value::Object(out)
}

pub fn emit(app: &AppHandle, event: &str, payload: Value) {
    if let Err(err) = app.emit(event, payload) {
        eprintln!("[events] could not send {event}: {err}");
    }
}

pub struct AppEvents {
    pub app: AppHandle,
    pub vault: SharedVault,
    pub prompts: Arc<Prompts>,
    pub local_network: Arc<AtomicU8>,
    pub share: cloud::ShareService,
    pub feedback: Arc<FeedbackPrompt>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

impl SessionEvents for AppEvents {
    fn progress(&self, session: &str, stage: Stage) {
        emit(
            &self.app,
            "ssh:progress",
            session_payload(session, json!({ "stage": stage })),
        );
    }

    fn log(&self, session: &str, line: &str, level: LogLevel) {
        emit(
            &self.app,
            "ssh:log",
            session_payload(session, json!({ "line": line, "level": level })),
        );
    }

    fn ready(&self, session: &str) {
        emit(&self.app, "ssh:ready", session_payload(session, json!({})));
        feedback::prompt(&self.app, self.feedback.record_connection(now_ms()));
    }

    fn data(&self, session: &str, text: &str, seq: u64) {
        emit(
            &self.app,
            "ssh:data",
            session_payload(session, json!({ "data": text, "seq": seq })),
        );
        self.share.publish_output(session, text);
    }

    fn closed(&self, session: &str, info: CloseInfo) {
        self.prompts.settle(session);
        // Viewers first: they are the ones waiting on the network.
        self.share.on_session_closed(session);
        emit(&self.app, "ssh:closed", session_payload(session, info));
    }

    fn error(&self, session: &str, message: &str) {
        self.prompts.settle(session);
        emit(
            &self.app,
            "ssh:error",
            session_payload(session, json!({ "message": message })),
        );
    }

    fn recording(&self, _session: &str, recording: Recording) {
        let Ok(recording) = serde_json::to_value(recording) else {
            return;
        };
        let vault = self.vault.clone();
        tauri::async_runtime::spawn(async move {
            match with_vault(&vault, move |vault| vault.save_session_history(&recording)).await {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => eprintln!("[history] recording not saved: {err}"),
                Err(err) => eprintln!("[history] {err}"),
            }
        });
    }

    fn host_connected(&self, host_id: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        update_host_and_notify(
            &self.app,
            &self.vault,
            json!({ "id": host_id, "lastConnectedAt": now }),
        );
    }

    fn os_detected(&self, host_id: &str, icon: &str) {
        update_host_and_notify(
            &self.app,
            &self.vault,
            json!({ "id": host_id, "icon": icon }),
        );
    }

    fn local_network_status(&self) -> LocalNetworkStatus {
        crate::local_network::status_from(self.local_network.load(Ordering::Relaxed))
    }

    fn confirm_host_key(&self, session: &str, prompt: HostKeyPrompt) -> BoxFuture<bool> {
        let answer = self.prompts.ask_host_key(session);
        emit(&self.app, "ssh:hostkey", session_payload(session, prompt));
        Box::pin(async move { answer.await.unwrap_or(false) })
    }

    fn request_password(&self, session: &str, prompt: PasswordPrompt) -> BoxFuture<Option<String>> {
        let answer = self.prompts.ask_password(session);
        emit(&self.app, "ssh:password", session_payload(session, prompt));
        Box::pin(async move { answer.await.ok().flatten() })
    }
}

/// Trusted host keys, read and written straight from the vault (they are
/// stored in the clear, so this works while the vault is locked).
pub struct VaultKnownHosts(pub SharedVault);

impl KnownHosts for VaultKnownHosts {
    fn get(&self, host: &str, port: u16) -> Option<String> {
        lock_vault(&self.0)
            .get_known_host_key(host, port)
            .unwrap_or_else(|err| {
                eprintln!("[known-hosts] lookup failed: {err}");
                None
            })
    }

    fn trust(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), String> {
        lock_vault(&self.0)
            .trust_host_key(host, port, fingerprint)
            .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_flatten_and_drop_nulls() {
        let prompt = HostKeyPrompt {
            host: "example.com".into(),
            port: 22,
            fingerprint: "abc".into(),
            changed: false,
            previous_fingerprint: None,
        };
        assert_eq!(
            session_payload("s1", prompt),
            json!({ "sessionId": "s1", "host": "example.com", "port": 22, "fingerprint": "abc", "changed": false })
        );
    }

    #[test]
    fn close_info_matches_the_electron_detail() {
        let info = CloseInfo {
            reason: ssh_core::events::CloseReason::Closed,
            exit_code: Some(3),
            message: None,
        };
        assert_eq!(
            session_payload("s1", info),
            json!({ "sessionId": "s1", "reason": "closed", "exitCode": 3 })
        );
    }
}
