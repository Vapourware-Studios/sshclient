//! The russh client handler: host-key checks, forwarded-agent channels, and
//! noticing when the transport dies.

use std::sync::{Arc, Mutex};

use russh::Channel;
use russh::client::{self, ChannelOpenHandle, DisconnectReason, Msg};
use russh::keys::PublicKeyOrCertificate;
use tokio::sync::watch;

use crate::error::SshError;
use crate::events::{KnownHosts, LogLevel, SessionEvents, Stage};
use crate::flags::AgentSocket;
use crate::keys::host_key_hash;
use crate::known_hosts::verify_host_key;
use crate::ready_timer::ReadyTimer;

#[derive(Debug, Default)]
pub(crate) struct LinkState {
    pub host_key_rejected: bool,
    /// Why the transport failed, if it did.
    pub transport_error: Option<String>,
}

/// Shared between the handler (owned by russh) and the session.
pub(crate) struct Link {
    pub session_id: String,
    pub host: String,
    pub port: u16,
    pub known_hosts: Arc<dyn KnownHosts>,
    pub events: Arc<dyn SessionEvents>,
    pub timer: ReadyTimer,
    pub agent: Option<AgentSocket>,
    pub state: Mutex<LinkState>,
    closed_tx: watch::Sender<bool>,
}

impl Link {
    pub fn new(
        session_id: String,
        host: String,
        port: u16,
        known_hosts: Arc<dyn KnownHosts>,
        events: Arc<dyn SessionEvents>,
        timer: ReadyTimer,
        agent: Option<AgentSocket>,
    ) -> Arc<Self> {
        let (closed_tx, _) = watch::channel(false);
        Arc::new(Self {
            session_id,
            host,
            port,
            known_hosts,
            events,
            timer,
            agent,
            state: Mutex::new(LinkState::default()),
            closed_tx,
        })
    }

    pub fn log(&self, line: &str, level: LogLevel) {
        self.events.log(&self.session_id, line, level);
    }

    pub fn state(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn mark_closed(&self) {
        self.closed_tx.send_replace(true);
    }

    /// Resolves once the transport is gone.
    pub async fn wait_closed(&self) {
        let mut rx = self.closed_tx.subscribe();
        let _ = rx.wait_for(|closed| *closed).await;
    }
}

pub(crate) struct ClientHandler {
    pub link: Arc<Link>,
}

impl client::Handler for ClientHandler {
    type Error = SshError;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, SshError> {
        let link = &self.link;
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_key else {
            link.log(
                "Server presented a host certificate, which is not supported",
                LogLevel::Error,
            );
            link.state().host_key_rejected = true;
            return Ok(false);
        };
        let fingerprint = host_key_hash(key)?;
        link.events.progress(&link.session_id, Stage::Hostkey);
        link.log(
            &format!("Server host key: SHA256:{fingerprint}"),
            LogLevel::Info,
        );

        let trusted = {
            let _prompt = link.timer.pause();
            verify_host_key(
                &link.session_id,
                &link.host,
                link.port,
                &fingerprint,
                link.known_hosts.as_ref(),
                link.events.as_ref(),
            )
            .await
        };
        if trusted {
            link.log("Host key trusted", LogLevel::Info);
        } else {
            link.log("Host key rejected", LogLevel::Error);
            link.state().host_key_rejected = true;
        }
        Ok(trusted)
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), SshError> {
        // Only answer if the user turned forwarding on; dropping `reply` rejects.
        let Some(socket) = self.link.agent.clone() else {
            return Ok(());
        };
        reply.accept().await;
        let link = self.link.clone();
        tokio::spawn(async move {
            if let Err(e) = crate::agent::proxy_agent_channel(socket, channel).await {
                link.log(&format!("Agent forwarding failed: {e}"), LogLevel::Error);
            }
        });
        Ok(())
    }

    async fn disconnected(&mut self, reason: DisconnectReason<SshError>) -> Result<(), SshError> {
        if let DisconnectReason::Error(e) = reason {
            self.link.state().transport_error = Some(e.to_string());
        }
        self.link.mark_closed();
        Ok(())
    }
}
