use thiserror::Error;

/// Messages the renderer shows keep the exact wording vault.js used.
#[derive(Debug, Error)]
pub enum VaultError {
    #[error("{0}")]
    Invalid(String),
    #[error("Vault is locked")]
    Locked,
    #[error("{0}")]
    Crypto(String),
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
}

impl VaultError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

pub type Result<T> = std::result::Result<T, VaultError>;
