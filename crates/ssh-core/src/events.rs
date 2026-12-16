//! How the engine talks to the app: notifications out, questions in.
//!
//! These mirror the handler object `src/main/main.js` passed to
//! `ssh.connect` (`onProgress`, `onData`, `onHostKey`, ...). The Tauri layer
//! implements them by emitting events and awaiting the renderer's answers.

use std::future::Future;
use std::pin::Pin;

use serde::Serialize;

use crate::net_hint::LocalNetworkStatus;
use crate::output::Frame;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Connecting,
    Hostkey,
    Authenticating,
    Keycopy,
    Sftp,
    Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Error,
    Debug,
    /// Terminal output logged while no terminal is attached yet.
    Output,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostKeyPrompt {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
    pub changed: bool,
    pub previous_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordPrompt {
    pub username: String,
    pub host: String,
    pub retry: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CloseReason {
    /// The user logged out or disconnected.
    Closed,
    /// The transport went away under us.
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseInfo {
    pub reason: CloseReason,
    pub exit_code: Option<u32>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recording {
    pub host: String,
    pub username: String,
    /// Unix epoch milliseconds.
    pub started_at: u64,
    pub duration: u64,
    pub frames: Vec<Frame>,
}

pub trait SessionEvents: Send + Sync + 'static {
    fn progress(&self, session: &str, stage: Stage);
    fn log(&self, session: &str, line: &str, level: LogLevel);
    fn ready(&self, session: &str);
    fn data(&self, session: &str, text: &str, seq: u64);
    fn closed(&self, session: &str, info: CloseInfo);
    fn error(&self, session: &str, message: &str);
    fn recording(&self, session: &str, recording: Recording);

    /// A saved host authenticated (the app stamps `lastConnectedAt`).
    fn host_connected(&self, _host_id: &str) {}
    /// The OS probe recognised the remote system.
    fn os_detected(&self, _host_id: &str, _icon: &str) {}
    /// macOS local-network permission, for clearer connect errors.
    fn local_network_status(&self) -> LocalNetworkStatus {
        LocalNetworkStatus::Unknown
    }

    /// Ask whether to trust an unknown or changed host key.
    fn confirm_host_key(&self, session: &str, prompt: HostKeyPrompt) -> BoxFuture<bool>;
    /// Ask for a password; `None` means the user cancelled.
    fn request_password(&self, session: &str, prompt: PasswordPrompt) -> BoxFuture<Option<String>>;
}

/// Trusted host keys, keyed by host and port. Backed by the vault.
pub trait KnownHosts: Send + Sync + 'static {
    fn get(&self, host: &str, port: u16) -> Option<String>;
    fn trust(&self, host: &str, port: u16, fingerprint: &str) -> Result<(), String>;
}
