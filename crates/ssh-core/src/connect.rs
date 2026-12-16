//! TCP connect, handshake and authentication, all under the ready timer.

use std::sync::Arc;

use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::PrivateKeyWithHashAlg;

use crate::agent::connect_agent;
use crate::algorithms;
use crate::auth::{AuthMethod, AuthPlan, AuthStep, PromptKind};
use crate::client::{ClientHandler, Link};
use crate::config::Resolved;
use crate::error::{Result, SshError};
use crate::events::{LogLevel, PasswordPrompt, Stage};
use crate::flags::AgentSocket;
use crate::net_hint::describe_connect_error;

/// ssh2's default for ServerAliveCountMax.
const DEFAULT_KEEPALIVE_MAX: usize = 3;
/// A server could keep sending keyboard-interactive questions forever.
const MAX_KBD_ROUNDS: usize = 10;

pub(crate) async fn establish(link: &Arc<Link>, r: &Resolved) -> Result<Handle<ClientHandler>> {
    let timer = link.timer.clone();
    let stream = timer
        .run(async {
            tokio::net::TcpStream::connect((r.host.as_str(), r.port))
                .await
                .map_err(|e| {
                    let status = link.events.local_network_status();
                    SshError::Remote(describe_connect_error(
                        &e,
                        &r.host,
                        cfg!(target_os = "macos"),
                        status,
                    ))
                })
        })
        .await?;
    stream.set_nodelay(true)?;

    let config = client::Config {
        preferred: algorithms::preferred(r.options.compress == Some(true)),
        keepalive_interval: r.options.keepalive_interval,
        keepalive_max: r
            .options
            .keepalive_count_max
            .unwrap_or(DEFAULT_KEEPALIVE_MAX),
        inactivity_timeout: None,
        nodelay: true,
        ..Default::default()
    };
    let handler = ClientHandler { link: link.clone() };
    let mut handle = timer
        .run(client::connect_stream(Arc::new(config), stream, handler))
        .await
        .map_err(|e| {
            if link.state().host_key_rejected {
                SshError::HostKeyRejected
            } else {
                e
            }
        })?;

    link.events
        .progress(&link.session_id, Stage::Authenticating);
    link.log("Encryption negotiated, authenticating…", LogLevel::Info);
    authenticate(&mut handle, link, r).await?;
    Ok(handle)
}

fn method_names(result: &AuthResult) -> Option<Vec<String>> {
    match result {
        AuthResult::Success => None,
        AuthResult::Failure {
            remaining_methods, ..
        } => Some(
            remaining_methods
                .iter()
                .map(|kind| <&'static str>::from(kind).to_string())
                .collect(),
        ),
    }
}

async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    link: &Arc<Link>,
    r: &Resolved,
) -> Result<()> {
    let user = r.username.as_str();
    let agent = r.agent();
    let mut plan = AuthPlan::new(r.key.is_some(), agent.is_some(), r.password.is_some(), true);
    let mut methods: Option<Vec<String>> = None;

    loop {
        let names: Option<Vec<&str>> = methods
            .as_ref()
            .map(|m| m.iter().map(String::as_str).collect());
        let step = plan.next(names.as_deref());
        let result: Option<AuthResult> = match step {
            AuthStep::GiveUp => return Err(SshError::AuthFailed),
            AuthStep::Try(AuthMethod::None) => Some(
                link.timer
                    .run(async { Ok(handle.authenticate_none(user).await?) })
                    .await?,
            ),
            AuthStep::Try(AuthMethod::PublicKey) => {
                let key = r.key.clone().ok_or(SshError::AuthFailed)?;
                Some(
                    link.timer
                        .run(async {
                            let hash = handle.best_supported_rsa_hash().await?.flatten();
                            Ok(handle
                                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(key, hash))
                                .await?)
                        })
                        .await?,
                )
            }
            AuthStep::Try(AuthMethod::Agent) => match agent {
                Some(socket) => {
                    link.timer
                        .run(agent_auth(handle, user, socket, link))
                        .await?
                }
                None => None,
            },
            AuthStep::Try(AuthMethod::Password) => {
                let password = r.password.clone().unwrap_or_default();
                Some(
                    link.timer
                        .run(async { Ok(handle.authenticate_password(user, password).await?) })
                        .await?,
                )
            }
            AuthStep::Prompt { kind, retry } => {
                link.log(
                    if retry {
                        "Password rejected, asking again…"
                    } else {
                        "Server is asking for a password…"
                    },
                    LogLevel::Info,
                );
                let entered = {
                    let _prompt = link.timer.pause();
                    let prompt = PasswordPrompt {
                        username: user.to_string(),
                        host: r.host.clone(),
                        retry,
                    };
                    link.events.request_password(&link.session_id, prompt).await
                };
                let Some(password) = entered.filter(|p| !p.is_empty()) else {
                    link.log("Password entry cancelled", LogLevel::Error);
                    return Err(SshError::AuthFailed);
                };
                Some(match kind {
                    PromptKind::Password => {
                        link.timer
                            .run(async { Ok(handle.authenticate_password(user, password).await?) })
                            .await?
                    }
                    PromptKind::KeyboardInteractive => {
                        link.timer
                            .run(keyboard_interactive(handle, user, &password))
                            .await?
                    }
                })
            }
        };
        match result {
            Some(AuthResult::Success) => return Ok(()),
            Some(failure) => methods = method_names(&failure),
            // Nothing was sent (e.g. the agent had no keys): methods unchanged.
            None => {}
        }
    }
}

async fn keyboard_interactive(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    password: &str,
) -> Result<AuthResult> {
    let mut response = handle
        .authenticate_keyboard_interactive_start(user, None::<String>)
        .await?;
    for _ in 0..MAX_KBD_ROUNDS {
        response = match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(AuthResult::Success),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods,
                partial_success,
            } => {
                return Ok(AuthResult::Failure {
                    remaining_methods,
                    partial_success,
                });
            }
            // Same as the Electron build: the one password answers every question.
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                let answers = prompts.iter().map(|_| password.to_string()).collect();
                handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await?
            }
        };
    }
    Err(SshError::AuthFailed)
}

/// Tries every key the agent holds. `None` if the agent could not be used.
async fn agent_auth(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    socket: &AgentSocket,
    link: &Arc<Link>,
) -> Result<Option<AuthResult>> {
    let mut agent = match connect_agent(socket).await {
        Ok(agent) => agent,
        Err(e) => {
            link.log(&e.to_string(), LogLevel::Error);
            return Ok(None);
        }
    };
    let identities = match agent.request_identities().await {
        Ok(ids) => ids,
        Err(e) => {
            link.log(&format!("SSH agent: {e}"), LogLevel::Error);
            return Ok(None);
        }
    };
    let hash = handle.best_supported_rsa_hash().await?.flatten();
    let mut last = None;
    for identity in identities {
        let public = identity.public_key().into_owned();
        let result = handle
            .authenticate_publickey_with(user, public, hash, &mut agent)
            .await
            .map_err(|e| SshError::Key(format!("SSH agent: {e}")))?;
        if result.success() {
            return Ok(Some(result));
        }
        last = Some(result);
    }
    Ok(last)
}
