//! The local SSH agent: used to sign during auth, and proxied to the remote
//! when agent forwarding is on.

use russh::Channel;
use russh::client::Msg;
use russh::keys::agent::client::{AgentClient, AgentStream};

use crate::error::{Result, SshError};
use crate::flags::AgentSocket;

pub(crate) type DynAgent = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

#[cfg(windows)]
const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

fn agent_error(e: impl std::fmt::Display) -> SshError {
    SshError::Key(format!("SSH agent: {e}"))
}

pub(crate) async fn connect_agent(socket: &AgentSocket) -> Result<DynAgent> {
    match socket {
        #[cfg(unix)]
        AgentSocket::Unix(path) => Ok(AgentClient::connect_uds(path)
            .await
            .map_err(agent_error)?
            .dynamic()),
        #[cfg(windows)]
        AgentSocket::WindowsSystem => {
            match AgentClient::connect_named_pipe(OPENSSH_AGENT_PIPE).await {
                Ok(client) => Ok(client.dynamic()),
                Err(_) => Ok(AgentClient::connect_pageant()
                    .await
                    .map_err(agent_error)?
                    .dynamic()),
            }
        }
        #[allow(unreachable_patterns)]
        _ => Err(agent_error("not available on this platform")),
    }
}

/// Pipes a forwarded-agent channel from the server to the local agent.
pub(crate) async fn proxy_agent_channel(socket: AgentSocket, channel: Channel<Msg>) -> Result<()> {
    let mut remote = channel.into_stream();
    match socket {
        #[cfg(unix)]
        AgentSocket::Unix(path) => {
            let mut local = tokio::net::UnixStream::connect(path).await?;
            tokio::io::copy_bidirectional(&mut remote, &mut local).await?;
            Ok(())
        }
        #[cfg(windows)]
        AgentSocket::WindowsSystem => {
            // Pageant has no stream interface; the OpenSSH agent pipe does.
            let mut local =
                tokio::net::windows::named_pipe::ClientOptions::new().open(OPENSSH_AGENT_PIPE)?;
            tokio::io::copy_bidirectional(&mut remote, &mut local).await?;
            Ok(())
        }
        #[allow(unreachable_patterns)]
        _ => Err(agent_error("forwarding is not available on this platform")),
    }
}
