//! SSH and SFTP engine for sshclient: the Rust port of `src/main/ssh.js`,
//! `src/main/sshFlags.js` and the key handlers in `src/main/main.js`.
//!
//! The crate knows nothing about Tauri or the vault. The app plugs in through
//! two traits: [`SessionEvents`] (everything the UI is told or asked) and
//! [`KnownHosts`] (trusted host keys, kept in the vault). [`SshManager`] is
//! the entry point.

pub mod algorithms;
pub mod auth;
pub mod config;
pub mod error;
pub mod events;
pub mod flags;
pub mod forward;
pub mod keycopy;
pub mod keys;
pub mod net_hint;
pub mod os_icon;
pub mod output;
pub mod paths;
pub mod sftp;

mod agent;
mod client;
mod connect;
mod exec;
mod known_hosts;
mod lifecycle;
mod ready_timer;
mod session;
mod sftp_api;

pub use config::{ConnectConfig, Mode};
pub use error::{Result, SshError};
pub use events::{
    BoxFuture, CloseInfo, CloseReason, HostKeyPrompt, KnownHosts, LogLevel, PasswordPrompt,
    Recording, SessionEvents, Stage,
};
pub use forward::{ForwardInfo, ForwardSpec};
pub use session::{Attach, SshManager};
pub use sftp::{EntryKind, SftpEntry};
