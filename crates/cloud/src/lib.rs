//! Account sync and terminal sharing for sshclient, ported from the
//! Electron build's `sync.js`, `share.js` and `shareFrame.js`. Nothing here
//! depends on Tauri: the app passes in how to reach the renderer.

pub mod account;
pub mod api;
pub mod canonical;
mod engine;
pub mod record;
pub mod share;
pub mod sync;

pub use account::{Account, Urls};
pub use api::{ApiError, HttpTransport, Transport};
pub use share::{ShareService, TerminalWriter};
pub use sync::{SyncHooks, SyncService};
