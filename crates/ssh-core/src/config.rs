//! What a connect request carries, and its validation into something the
//! engine can use. Port of `buildConnectConfig` in `src/main/ssh.js`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use russh::keys::PrivateKey;
use serde::Deserialize;

use crate::error::{Result, SshError};
use crate::flags::{AgentSocket, FlagOptions, parse_flags};

pub const DEFAULT_PORT: u16 = 22;
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(20);
pub const DEFAULT_COLS: u32 = 80;
pub const DEFAULT_ROWS: u32 = 24;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Shell,
    Sftp,
    /// Log in, append a public key to `authorized_keys`, log out.
    Keycopy,
}

/// The connect request, as the renderer sends it (after the app has filled in
/// secrets from the vault).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConnectConfig {
    /// Saved host id, if this is a saved host.
    pub id: Option<String>,
    pub icon: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub username: String,
    pub private_key: Option<String>,
    pub private_key_path: Option<PathBuf>,
    pub passphrase: Option<String>,
    pub password: Option<String>,
    pub flags: Option<String>,
    /// A key to install in `authorized_keys` once logged in.
    pub public_key: Option<String>,
    pub mode: Mode,
    pub cols: Option<u32>,
    pub rows: Option<u32>,
}

/// A validated request.
#[derive(Debug, Clone)]
pub(crate) struct Resolved {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub key: Option<Arc<PrivateKey>>,
    pub password: Option<String>,
    pub options: FlagOptions,
    pub ready_timeout: Duration,
    pub public_key: Option<String>,
    pub mode: Mode,
    pub cols: u32,
    pub rows: u32,
    pub host_id: Option<String>,
    pub detect_icon: bool,
}

impl Resolved {
    /// The agent to use for auth and forwarding, only when ForwardAgent is on
    /// (as in the Electron build).
    pub fn agent(&self) -> Option<&AgentSocket> {
        self.options
            .agent
            .as_ref()
            .filter(|_| self.options.agent_forward == Some(true))
    }
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value.as_ref().filter(|v| !v.is_empty()).cloned()
}

fn load_key(config: &ConnectConfig) -> Result<Option<Arc<PrivateKey>>> {
    let text = match (&config.private_key_path, non_empty(&config.private_key)) {
        (Some(path), _) => std::fs::read_to_string(path)?,
        (None, Some(text)) => text,
        (None, None) => return Ok(None),
    };
    let passphrase = non_empty(&config.passphrase);
    russh::keys::decode_secret_key(&text, passphrase.as_deref())
        .map(|key| Some(Arc::new(key)))
        .map_err(|e| SshError::invalid(format!("Cannot parse privateKey: {e}")))
}

pub(crate) fn resolve(
    config: &ConnectConfig,
    agent_socket: impl Fn() -> Option<AgentSocket>,
) -> Result<Resolved> {
    if config.host.trim().is_empty() || config.username.is_empty() {
        return Err(SshError::invalid("host and username are required"));
    }
    let public_key = non_empty(&config.public_key);
    if config.mode == Mode::Keycopy && public_key.is_none() {
        return Err(SshError::invalid(
            "A public key is required to copy a key to a host",
        ));
    }

    let parsed = parse_flags(config.flags.as_deref().unwrap_or(""), agent_socket);
    if !parsed.errors.is_empty() {
        return Err(SshError::invalid(parsed.errors.join("; ")));
    }

    Ok(Resolved {
        host: config.host.clone(),
        port: config.port.filter(|p| *p != 0).unwrap_or(DEFAULT_PORT),
        username: config.username.clone(),
        key: load_key(config)?,
        password: non_empty(&config.password),
        ready_timeout: parsed
            .options
            .ready_timeout
            .unwrap_or(DEFAULT_READY_TIMEOUT),
        options: parsed.options,
        public_key,
        mode: config.mode,
        cols: config.cols.filter(|c| *c > 0).unwrap_or(DEFAULT_COLS),
        rows: config.rows.filter(|r| *r > 0).unwrap_or(DEFAULT_ROWS),
        host_id: config.id.clone(),
        detect_icon: config.id.is_some() && non_empty(&config.icon).is_none(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> ConnectConfig {
        ConnectConfig {
            host: "example.com".into(),
            username: "demo".into(),
            ..Default::default()
        }
    }

    #[test]
    fn requires_host_and_username() {
        let err = resolve(&ConnectConfig::default(), || None).unwrap_err();
        assert_eq!(err.to_string(), "host and username are required");
    }

    #[test]
    fn keycopy_needs_a_public_key() {
        let config = ConnectConfig {
            mode: Mode::Keycopy,
            ..base()
        };
        assert!(
            resolve(&config, || None)
                .unwrap_err()
                .to_string()
                .contains("public key is required")
        );
    }

    #[test]
    fn applies_defaults_and_flags() {
        let config = ConnectConfig {
            flags: Some("ConnectTimeout=5 Compression=yes".into()),
            ..base()
        };
        let r = resolve(&config, || None).unwrap();
        assert_eq!(r.port, 22);
        assert_eq!((r.cols, r.rows), (80, 24));
        assert_eq!(r.ready_timeout, Duration::from_secs(5));
        assert_eq!(r.options.compress, Some(true));
        assert!(r.key.is_none() && r.agent().is_none());
    }

    #[test]
    fn bad_flags_fail_the_connect_with_every_error() {
        let config = ConnectConfig {
            flags: Some("Bogus=1 port=2".into()),
            ..base()
        };
        let err = resolve(&config, || None).unwrap_err().to_string();
        assert!(
            err.contains("Unsupported flag") && err.contains("; ") && err.contains("saved host")
        );
    }

    #[test]
    fn an_unreadable_key_fails_before_any_network_traffic() {
        let config = ConnectConfig {
            private_key: Some("not a key".into()),
            ..base()
        };
        assert!(
            resolve(&config, || None)
                .unwrap_err()
                .to_string()
                .starts_with("Cannot parse privateKey")
        );
    }

    #[test]
    fn saved_hosts_without_an_icon_get_one_detected() {
        let config = ConnectConfig {
            id: Some("h1".into()),
            ..base()
        };
        assert!(resolve(&config, || None).unwrap().detect_icon);
        let config = ConnectConfig {
            id: Some("h1".into()),
            icon: Some("ubuntu".into()),
            ..base()
        };
        assert!(!resolve(&config, || None).unwrap().detect_icon);
    }
}
