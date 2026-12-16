//! Local port forwarding (`ssh -L`). Port of `startForward` / `stopForward`.

use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::error::{Result, SshError};
use crate::lifecycle::not_found;
use crate::session::{SshManager, lock};

const DEFAULT_BIND_HOST: &str = "127.0.0.1";

/// A port as the renderer sends it: the form fields give strings ("8080"),
/// other callers give numbers. Either way it is checked, never trusted.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum PortValue {
    Number(f64),
    Text(String),
}

impl PortValue {
    /// Same coercion as JS `Number()`: trimmed text, and empty means 0.
    fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            Self::Text(t) if t.trim().is_empty() => Some(0.0),
            Self::Text(t) => t.trim().parse().ok(),
        }
    }
}

/// As the renderer sends it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForwardSpec {
    pub bind_host: Option<String>,
    pub bind_port: Option<PortValue>,
    pub target_host: Option<String>,
    pub target_port: Option<PortValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardInfo {
    pub id: String,
    pub bind_host: String,
    pub bind_port: u16,
    pub target_host: String,
    pub target_port: u16,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ValidForward {
    pub bind_host: String,
    pub bind_port: u16,
    pub target_host: String,
    pub target_port: u16,
}

fn port(value: Option<&PortValue>, min: u16) -> Option<u16> {
    let v = value?.as_number()?;
    (v.fract() == 0.0 && v >= f64::from(min) && v <= f64::from(u16::MAX)).then_some(v as u16)
}

pub(crate) fn validate(spec: &ForwardSpec) -> Result<ValidForward> {
    let bind_host = spec
        .bind_host
        .clone()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| DEFAULT_BIND_HOST.into());
    let target_host = spec.target_host.as_deref().unwrap_or("").trim().to_string();
    match (
        port(spec.bind_port.as_ref(), 0),
        port(spec.target_port.as_ref(), 1),
    ) {
        (Some(bind_port), Some(target_port)) if !target_host.is_empty() => Ok(ValidForward {
            bind_host,
            bind_port,
            target_host,
            target_port,
        }),
        _ => Err(SshError::invalid(
            "Valid local and destination ports are required",
        )),
    }
}

impl SshManager {
    pub async fn start_forward(&self, session_id: &str, spec: &ForwardSpec) -> Result<ForwardInfo> {
        let session = self.inner.session(session_id).ok_or_else(not_found)?;
        let v = validate(spec)?;
        let listener = TcpListener::bind((v.bind_host.as_str(), v.bind_port)).await?;
        let bound_port = listener.local_addr()?.port();

        let (target_host, target_port) = (v.target_host.clone(), v.target_port);
        let tunnel_owner = session.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut socket, peer)) = listener.accept().await {
                let s = tunnel_owner.clone();
                let host = target_host.clone();
                tokio::spawn(async move {
                    let opened = s
                        .handle
                        .channel_open_direct_tcpip(
                            host,
                            u32::from(target_port),
                            peer.ip().to_string(),
                            u32::from(peer.port()),
                        )
                        .await;
                    if let Ok(channel) = opened {
                        let mut remote = channel.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut socket, &mut remote).await;
                    }
                });
            }
        });

        let id = Uuid::new_v4().to_string();
        lock(&session.forwards).insert(id.clone(), task.abort_handle());
        Ok(ForwardInfo {
            id,
            bind_host: v.bind_host,
            bind_port: bound_port,
            target_host: v.target_host,
            target_port,
        })
    }

    pub fn stop_forward(&self, session_id: &str, forward_id: &str) -> bool {
        let Some(session) = self.inner.session(session_id) else {
            return false;
        };
        match lock(&session.forwards).remove(forward_id) {
            Some(task) => {
                task.abort();
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(bind: Option<f64>, target_host: &str, target: Option<f64>) -> ForwardSpec {
        ForwardSpec {
            bind_host: None,
            bind_port: bind.map(PortValue::Number),
            target_host: Some(target_host.into()),
            target_port: target.map(PortValue::Number),
        }
    }

    #[test]
    fn accepts_ports_typed_into_the_form_as_text() {
        let text = |s: &str| Some(PortValue::Text(s.into()));
        let form = ForwardSpec {
            bind_host: None,
            bind_port: text(" 8080 "),
            target_host: Some("h".into()),
            target_port: text("22"),
        };
        let v = validate(&form).unwrap();
        assert_eq!((v.bind_port, v.target_port), (8080, 22));
        let bad = ForwardSpec {
            target_port: text("ssh"),
            ..form
        };
        assert!(validate(&bad).is_err());
    }

    #[test]
    fn defaults_to_loopback_and_allows_an_ephemeral_bind_port() {
        let v = validate(&spec(Some(0.0), " db.internal ", Some(5432.0))).unwrap();
        assert_eq!(
            v,
            ValidForward {
                bind_host: "127.0.0.1".into(),
                bind_port: 0,
                target_host: "db.internal".into(),
                target_port: 5432
            }
        );
    }

    #[test]
    fn rejects_bad_ports_and_a_missing_target() {
        for bad in [
            spec(Some(-1.0), "h", Some(80.0)),
            spec(Some(70000.0), "h", Some(80.0)),
            spec(Some(8080.5), "h", Some(80.0)),
            spec(Some(8080.0), "h", Some(0.0)),
            spec(Some(8080.0), "h", None),
            spec(None, "h", Some(80.0)),
            spec(Some(8080.0), "  ", Some(80.0)),
        ] {
            assert!(
                validate(&bad)
                    .unwrap_err()
                    .to_string()
                    .contains("Valid local and destination ports"),
                "{bad:?}"
            );
        }
    }
}
