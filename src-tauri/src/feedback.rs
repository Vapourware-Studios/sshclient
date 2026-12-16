//! The proactive feedback prompt and the feedback form, ported from
//! feedbackPrompt.js and the `feedback:*` handlers in main.js.
//!
//! The prompt's state is its own small JSON file in the data folder, not in
//! the vault: it has to work before the vault is unlocked, and it is not
//! sensitive. Same file and fields as Electron's, so it imports as is.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use cloud::Transport;
use cloud::api::{ApiRequest, Method};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::env;

pub const STATE_FILE: &str = "feedback-state.json";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Minimum gap between any two prompts, whatever the reason.
const COOLDOWN_MS: i64 = 10 * DAY_MS;
const MILESTONE_STEP: u64 = 50;
const INSTALL_DAYS_THRESHOLD_MS: i64 = 14 * DAY_MS;
const FEEDBACK_URL_VAR: &str = "SSHCLIENT_FEEDBACK_URL";
const DEFAULT_FEEDBACK_URL: &str = "https://feedback.vapourware-studios.net/feedback";
const MAX_MESSAGE_LEN: usize = 4000;
const MAX_EMAIL_LEN: usize = 320;
const CATEGORIES: [&str; 3] = ["bug", "idea", "other"];

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptState {
    pub conn_count: u64,
    pub installed_at: i64,
    pub last_seen_version: Option<String>,
    pub last_prompt_at: i64,
    pub opted_out: bool,
    pub crashed_last_session: bool,
    pub shown_install_days: bool,
    pub shown_update_for_version: Option<String>,
    pub shown_first_sftp_transfer: bool,
}

impl Default for PromptState {
    fn default() -> Self {
        Self {
            conn_count: 0,
            installed_at: now_ms(),
            last_seen_version: None,
            last_prompt_at: 0,
            opted_out: false,
            crashed_last_session: false,
            shown_install_days: false,
            shown_update_for_version: None,
            shown_first_sftp_transfer: false,
        }
    }
}

/// Decides when to ask for feedback. Every `record_*`/`check_*` returns the
/// reason to show a prompt for, if any.
pub struct FeedbackPrompt {
    path: PathBuf,
    state: Mutex<PromptState>,
}

impl FeedbackPrompt {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(STATE_FILE);
        let state = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            state: Mutex::new(state),
        }
    }

    fn with<T>(&self, work: impl FnOnce(&mut PromptState) -> T) -> T {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let out = work(&mut state);
        if let Ok(json) = serde_json::to_string(&*state) {
            // Best effort, as in Electron: a lost write costs one prompt.
            let _ = std::fs::write(&self.path, json);
        }
        out
    }

    fn cooling_down(state: &PromptState, now: i64) -> bool {
        now - state.last_prompt_at < COOLDOWN_MS
    }

    /// Starts the cooldown and hands back the reason.
    fn consume(state: &mut PromptState, now: i64, reason: &'static str) -> Option<&'static str> {
        state.last_prompt_at = now;
        Some(reason)
    }

    /// Run once at startup: a crash last session, an update since the last
    /// run, or two weeks since install. A trigger blocked by the cooldown is
    /// spent, not queued.
    pub fn check_startup(&self, version: &str, now: i64) -> Option<&'static str> {
        self.with(|state| {
            if state.opted_out {
                return None;
            }
            if state.crashed_last_session {
                state.crashed_last_session = false;
                if !Self::cooling_down(state, now) {
                    return Self::consume(state, now, "crash");
                }
            }
            let fresh_install = state.last_seen_version.is_none();
            let updated = !fresh_install && state.last_seen_version.as_deref() != Some(version);
            if updated && state.shown_update_for_version.as_deref() != Some(version) {
                state.shown_update_for_version = Some(version.to_owned());
                if !Self::cooling_down(state, now) {
                    return Self::consume(state, now, "update");
                }
            }
            state.last_seen_version = Some(version.to_owned());
            if !state.shown_install_days && now - state.installed_at >= INSTALL_DAYS_THRESHOLD_MS {
                state.shown_install_days = true;
                if !Self::cooling_down(state, now) {
                    return Self::consume(state, now, "install-days");
                }
            }
            None
        })
    }

    /// Best effort, from a panic hook: the next launch asks what happened.
    pub fn record_crash(&self) {
        self.with(|state| state.crashed_last_session = true);
    }

    pub fn record_connection(&self, now: i64) -> Option<&'static str> {
        self.with(|state| {
            if state.opted_out {
                return None;
            }
            state.conn_count += 1;
            let first = state.conn_count == 1;
            let milestone = first || state.conn_count % MILESTONE_STEP == 0;
            if !milestone || Self::cooling_down(state, now) {
                return None;
            }
            Self::consume(
                state,
                now,
                if first {
                    "first-connection"
                } else {
                    "milestone"
                },
            )
        })
    }

    pub fn record_sftp_transfer(&self, now: i64) -> Option<&'static str> {
        self.with(|state| {
            if state.opted_out || state.shown_first_sftp_transfer {
                return None;
            }
            state.shown_first_sftp_transfer = true;
            if Self::cooling_down(state, now) {
                return None;
            }
            Self::consume(state, now, "first-sftp-transfer")
        })
    }

    pub fn opt_out(&self) {
        self.with(|state| state.opted_out = true);
    }
}

/// Sends `feedback:prompt` when a trigger fired.
pub fn prompt<R: Runtime>(app: &AppHandle<R>, reason: Option<&'static str>) {
    if let Some(reason) = reason {
        let _ = app.emit("feedback:prompt", json!({ "reason": reason }));
    }
}

pub struct FeedbackState {
    pub prompt: Arc<FeedbackPrompt>,
    pub transport: Arc<dyn Transport>,
}

/// The form's fields, validated the way main.js did.
pub fn build_payload(form: &Value, diagnostics: Value) -> Result<Value, String> {
    let message = form
        .get("message")
        .map(|m| match m {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let message = message.trim();
    if message.is_empty() {
        return Err("Feedback message is empty".into());
    }
    if message.encode_utf16().count() > MAX_MESSAGE_LEN {
        return Err(format!(
            "Feedback is too long ({MAX_MESSAGE_LEN} characters max)"
        ));
    }
    let category = form
        .get("category")
        .and_then(Value::as_str)
        .filter(|c| CATEGORIES.contains(c))
        .unwrap_or("other");
    let contact = form
        .get("contactEmail")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|email| !email.is_empty())
        .map(|email| email.chars().take(MAX_EMAIL_LEN).collect::<String>());
    let include = form
        .get("includeDiagnostics")
        .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)));
    let mut payload = json!({
        "message": message,
        "category": category,
        "includeDiagnostics": include,
    });
    if let Some(contact) = contact {
        payload["contactEmail"] = json!(contact);
    }
    if include {
        payload["diagnostics"] = diagnostics;
    }
    Ok(payload)
}

fn diagnostics<R: Runtime>(app: &AppHandle<R>) -> Value {
    let host = env::current();
    json!({
        "appVersion": app.package_info().version.to_string(),
        "platform": host.platform,
        "osVersion": host.os_version,
        "arch": host.arch,
        "tauriVersion": tauri::VERSION,
        "packaged": !tauri::is_dev(),
    })
}

#[tauri::command]
pub async fn feedback_submit<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, FeedbackState>,
    payload: Option<Value>,
) -> Result<Value, ()> {
    let form = payload.unwrap_or_else(|| json!({}));
    let body = match build_payload(&form, diagnostics(&app)) {
        Ok(body) => body,
        Err(err) => return Ok(json!({ "error": err })),
    };
    let url = std::env::var(FEEDBACK_URL_VAR)
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| DEFAULT_FEEDBACK_URL.to_owned());
    let request = ApiRequest {
        method: Method::Post,
        url,
        token: None,
        body: Some(body),
    };
    Ok(match state.transport.send(request).await {
        Err(err) => json!({ "error": err }),
        Ok(reply) if (200..300).contains(&reply.status) => json!({ "ok": true }),
        Ok(reply) => {
            let error = reply
                .json
                .get("error")
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Feedback server error ({})", reply.status));
            json!({ "error": error })
        }
    })
}

#[tauri::command]
pub fn feedback_opt_out(state: State<'_, FeedbackState>) {
    state.prompt.opt_out();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt_in(dir: &Path) -> FeedbackPrompt {
        FeedbackPrompt::load(dir)
    }

    #[test]
    fn first_connection_then_every_fiftieth_outside_the_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let p = prompt_in(dir.path());
        let t0 = 1_000 * DAY_MS;
        assert_eq!(p.record_connection(t0), Some("first-connection"));
        for _ in 2..50 {
            assert_eq!(p.record_connection(t0 + DAY_MS), None);
        }
        // 50th, but still inside the cooldown.
        assert_eq!(p.record_connection(t0 + DAY_MS), None);
        for _ in 51..100 {
            p.record_connection(t0 + 20 * DAY_MS);
        }
        assert_eq!(p.record_connection(t0 + 20 * DAY_MS), Some("milestone"));
    }

    #[test]
    fn startup_triggers_crash_update_and_install_age() {
        let dir = tempfile::tempdir().unwrap();
        let p = prompt_in(dir.path());
        let installed = p.state.lock().unwrap().installed_at;
        assert_eq!(p.check_startup("0.2.0", installed), None);
        p.record_crash();
        assert_eq!(p.check_startup("0.2.0", installed + DAY_MS), Some("crash"));
        assert_eq!(
            p.check_startup("0.3.0", installed + 12 * DAY_MS),
            Some("update")
        );
        assert_eq!(p.check_startup("0.3.0", installed + 13 * DAY_MS), None);
        assert_eq!(
            p.check_startup("0.3.0", installed + 30 * DAY_MS),
            Some("install-days")
        );
    }

    #[test]
    fn state_survives_a_restart_and_opting_out_silences_everything() {
        let dir = tempfile::tempdir().unwrap();
        prompt_in(dir.path()).record_connection(5);
        let reloaded = prompt_in(dir.path());
        assert_eq!(reloaded.state.lock().unwrap().conn_count, 1);
        reloaded.opt_out();
        assert_eq!(reloaded.record_sftp_transfer(100 * DAY_MS), None);
        assert_eq!(prompt_in(dir.path()).check_startup("9.9.9", 0), None);
    }

    #[test]
    fn electron_state_files_load_as_is() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(STATE_FILE),
            r#"{"connCount":7,"installedAt":1,"lastSeenVersion":"0.1.0","lastPromptAt":0,
               "optedOut":false,"crashedLastSession":false,"shownInstallDays":true,
               "shownUpdateForVersion":null,"shownFirstSftpTransfer":false}"#,
        )
        .unwrap();
        let p = prompt_in(dir.path());
        assert_eq!(p.state.lock().unwrap().conn_count, 7);
        assert_eq!(p.check_startup("0.2.0", 100 * DAY_MS), Some("update"));
    }

    #[test]
    fn the_form_is_validated_like_main_js() {
        let diag = json!({ "appVersion": "x" });
        assert_eq!(
            build_payload(&json!({ "message": "   " }), diag.clone()),
            Err("Feedback message is empty".into())
        );
        assert_eq!(
            build_payload(&json!({ "message": "x".repeat(4001) }), diag.clone()),
            Err("Feedback is too long (4000 characters max)".into())
        );
        let ok = build_payload(
            &json!({ "message": " hi ", "category": "weird", "contactEmail": " demo@example.com ", "includeDiagnostics": true }),
            diag.clone(),
        )
        .unwrap();
        assert_eq!(
            ok,
            json!({
                "message": "hi", "category": "other", "includeDiagnostics": true,
                "contactEmail": "demo@example.com", "diagnostics": diag
            })
        );
        let bare =
            build_payload(&json!({ "message": "hi", "category": "bug" }), json!({})).unwrap();
        assert!(bare.get("diagnostics").is_none() && bare.get("contactEmail").is_none());
    }
}
