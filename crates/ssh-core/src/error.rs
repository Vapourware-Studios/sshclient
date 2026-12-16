use thiserror::Error;

/// Every failure the engine reports. The `Display` text is what reaches the
/// user, so it stays plain and mirrors the wording the Electron build used.
#[derive(Debug, Error)]
pub enum SshError {
    /// Bad input from the caller: a missing field, a bad flag, an unsafe path.
    #[error("{0}")]
    Invalid(String),
    #[error("SSH session not found")]
    SessionNotFound,
    #[error("Timed out while waiting for handshake")]
    Timeout,
    #[error("Host denied (verification failed)")]
    HostKeyRejected,
    #[error("All configured authentication methods failed")]
    AuthFailed,
    #[error("{0}")]
    Ssh(#[from] russh::Error),
    #[error("{0}")]
    Sftp(#[from] russh_sftp::client::error::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Key(String),
    /// A remote command or channel failed with a message worth showing as-is.
    #[error("{0}")]
    Remote(String),
}

impl SshError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

pub type Result<T> = std::result::Result<T, SshError>;
