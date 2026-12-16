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

pub use error::{Result, VaultError};
pub use keys::NewKey;
pub use known_hosts::KnownHost;
pub use store::{FILE_NAME, PasswordChange, Vault};
