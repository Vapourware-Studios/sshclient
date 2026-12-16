//! Encrypted local store for sshclient: hosts, Keychain keys, snippets,
//! session recordings and trusted host keys. The Rust port of
//! `src/main/vault.js`, reading and writing the same `vault.sqlite`.

mod crypto;
mod error;
mod hosts;
mod js;
mod keys;
mod known_hosts;
mod records;
mod store;
mod sync_store;

pub use crypto::{Key, Sealed, derive_key};
pub use error::{Result, VaultError};
pub use keys::NewKey;
pub use known_hosts::KnownHost;
pub use store::{FILE_NAME, PasswordChange, Vault};
pub use sync_store::{
    KNOWN_HOST, SyncItem, SyncState, known_host_sync_id, unwrap_with_key, wrap_with_key,
};
