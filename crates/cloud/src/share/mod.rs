//! Sharing a live terminal with other people, ported from share.js.
//!
//! The relay in the middle is blind: everything a terminal says (output, its
//! size, a guest's keystrokes) is sealed here under a key generated on this
//! machine. The key travels only in the fragment of the share link, which
//! browsers never send, so the server sees ciphertext, member ids and device
//! names.
//!
//! The owner holds the terminal and is the only thing that writes to it. A
//! viewer is read-only until the owner hands it the keyboard, and even then
//! its keystrokes go relay -> owner -> terminal. Who holds the keyboard is
//! this app's own `granted`, never what the relay last claimed, and a share
//! link opens nothing until the user has said yes to it.

pub mod frame;
mod owner;
pub mod socket;
mod viewer;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedSender;

use crate::api::Method;
use crate::sync::{Notify, SyncService, lock};
use frame::ShareKey;
use socket::Outbound;

pub use owner::Owner;
pub use viewer::Viewer;

/// The relay gives a dropped owner 30s to come back; give up a little
/// before that rather than reconnect into a share that has ended.
const RECONNECT_DELAYS_MS: [u64; 6] = [500, 1000, 2000, 4000, 8000, 12000];

/// Writes keystrokes to a terminal: `(kind, session_id, data)` where kind is
/// `ssh`, `local` or `serial`.
pub type TerminalWriter = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

#[derive(Default)]
struct State {
    owned: HashMap<String, Owner>,
    joined: HashMap<String, Viewer>,
    sizes: HashMap<String, (u32, u32)>,
    starting: HashMap<String, tokio::sync::watch::Receiver<Option<Result<Value, String>>>>,
    pending_join: Option<viewer::PendingJoin>,
}

struct Inner {
    sync: SyncService,
    notify: Notify,
    terminal: TerminalWriter,
    runtime: Handle,
    state: Mutex<State>,
    next_token: AtomicU64,
}

#[derive(Clone)]
pub struct ShareService(Arc<Inner>);

/// The connection a share holds while it is live, plus what it needs to
/// reconnect. Shared by owners and viewers.
struct Link {
    /// Identifies this share across reconnects, so a task left over from an
    /// earlier share of the same terminal cannot touch a newer one.
    token: u64,
    share_id: String,
    key: Option<ShareKey>,
    member_id: Option<u16>,
    seq: u64,
    seen: HashMap<u16, u64>,
    outbound: Option<UnboundedSender<Outbound>>,
    attempt: usize,
    dead: bool,
    status: String,
    error: Option<String>,
    members: Vec<Value>,
}

impl Link {
    fn new(token: u64, share_id: String, key: ShareKey, member_id: Option<u16>) -> Self {
        Self {
            token,
            share_id,
            key: Some(key),
            member_id,
            seq: 0,
            seen: HashMap::new(),
            outbound: None,
            attempt: 0,
            dead: false,
            status: "connecting".into(),
            error: None,
            members: Vec::new(),
        }
    }

    fn send(&self, message: Outbound) {
        if let Some(outbound) = &self.outbound {
            let _ = outbound.send(message);
        }
    }

    fn send_control(&self, message: Value) {
        self.send(Outbound::Text(message.to_string()));
    }

    fn is_open(&self) -> bool {
        self.outbound.is_some()
    }

    /// Seals and queues one frame per chunk of `payload`.
    fn send_frames(&mut self, kind: u8, payload: &[u8]) {
        if !self.is_open() {
            return;
        }
        let (Some(key), Some(member_id)) = (&self.key, self.member_id) else {
            return;
        };
        let mut frames = Vec::new();
        for part in frame::chunk(payload) {
            if let Ok(sealed) = frame::seal(
                key,
                self.share_id.as_bytes(),
                member_id,
                self.seq,
                kind,
                part,
            ) {
                frames.push(sealed);
            }
            self.seq += 1;
        }
        for sealed in frames {
            self.send(Outbound::Binary(sealed));
        }
    }

    fn unseal(&mut self, data: &[u8]) -> Option<frame::Opened> {
        let key = self.key.as_ref()?;
        frame::open(key, self.share_id.as_bytes(), &mut self.seen, data)
    }

    /// Takes the link out of service: closes the socket after anything
    /// already queued, then drops the key. Dropping it (rather than zeroing
    /// it, which would leave a valid all-zero key) means anything that still
    /// slips through fails to open.
    fn retire(&mut self, reason: &str) {
        self.dead = true;
        if let Some(outbound) = self.outbound.take() {
            let _ = outbound.send(Outbound::Close(reason.to_owned()));
        }
        self.key = None;
    }
}

fn is_member(member: &Value) -> bool {
    member
        .get("id")
        .is_some_and(|id| id.is_i64() || id.is_u64())
}

fn as_members(members: &Value) -> Option<Vec<Value>> {
    let list = members.as_array()?;
    list.iter().all(is_member).then(|| list.clone())
}

/// A member id, or `null` for "nobody".
fn member_id_or_null(value: Option<&Value>) -> Option<Option<i64>> {
    match value {
        Some(Value::Null) => Some(None),
        Some(value) => value.as_i64().map(Some),
        None => None,
    }
}

fn int_field(message: &Value, field: &str) -> Option<i64> {
    message.get(field).and_then(Value::as_i64)
}

fn upsert_member(members: &[Value], member: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = members
        .iter()
        .filter(|m| m.get("id") != member.get("id"))
        .cloned()
        .collect();
    out.push(member.clone());
    out
}

fn remove_member(members: &[Value], id: i64) -> Vec<Value> {
    members
        .iter()
        .filter(|m| m.get("id").and_then(Value::as_i64) != Some(id))
        .cloned()
        .collect()
}

fn parse_control(data: &[u8]) -> Option<Value> {
    let message: Value = serde_json::from_slice(data).ok()?;
    message.get("type")?.as_str()?;
    Some(message)
}

impl ShareService {
    pub fn new(
        sync: SyncService,
        notify: Notify,
        terminal: TerminalWriter,
        runtime: Handle,
    ) -> Self {
        Self(Arc::new(Inner {
            sync,
            notify,
            terminal,
            runtime,
            state: Mutex::new(State::default()),
            next_token: AtomicU64::new(1),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.0.state)
    }

    fn notify(&self, channel: &str, payload: Value) {
        (self.0.notify)(channel, payload);
    }

    fn next_token(&self) -> u64 {
        self.0.next_token.fetch_add(1, Ordering::Relaxed)
    }

    fn socket_url(&self, share_id: &str, owner: bool) -> Result<String, String> {
        let api = self.0.sync.urls().api_url;
        let mut url =
            url::Url::parse(&format!("{api}/v1/share/{share_id}/ws")).map_err(|e| e.to_string())?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|()| "Invalid share server URL".to_owned())?;
        if owner {
            url.query_pairs_mut().append_pair("role", "owner");
        }
        Ok(url.into())
    }

    /// Ends a share at the relay too. The one path that does not go through
    /// the socket, for when the socket had already dropped.
    async fn delete_share(&self, share_id: &str) {
        let token = self.0.sync.account().map(|account| account.token);
        self.delete_share_with(share_id, token).await;
    }

    /// The token is passed in so a caller about to lock the vault can read
    /// it first: by the time this runs the account may be unreadable.
    async fn delete_share_with(&self, share_id: &str, token: Option<String>) {
        let Some(token) = token else {
            return;
        };
        let _ = self
            .0
            .sync
            .api(
                Method::Delete,
                &format!("/v1/share/{share_id}"),
                Some(&token),
                None,
            )
            .await;
    }

    fn reconnect_delay(attempt: usize) -> Option<Duration> {
        RECONNECT_DELAYS_MS
            .get(attempt)
            .map(|ms| Duration::from_millis(*ms))
    }

    /// Called when the account changes: a held invite may now be offered.
    pub fn on_account_changed(&self) {
        self.offer_pending_join();
    }

    pub fn on_vault_unlocked(&self) {
        self.offer_pending_join();
    }

    /// Locking up locks others out too: a share would otherwise keep
    /// streaming to people the user just walked away from.
    pub fn on_vault_locked(&self) {
        self.shutdown("locked");
    }

    /// Ends every share this app is part of.
    pub fn shutdown(&self, reason: &str) {
        let ended: Vec<String> = {
            let mut state = self.state();
            let sessions: Vec<String> = state.owned.keys().cloned().collect();
            sessions
                .into_iter()
                .filter_map(|session| self.finish_share_locked(&mut state, &session, reason, true))
                .collect()
        };
        let token = self.0.sync.account().map(|account| account.token);
        for share_id in ended {
            // Not awaited: locking must not wait on the network, and the
            // sockets have already been told.
            let service = self.clone();
            let token = token.clone();
            self.0
                .runtime
                .spawn(async move { service.delete_share_with(&share_id, token).await });
        }
        let viewing: Vec<String> = self.state().joined.keys().cloned().collect();
        for share_id in viewing {
            self.leave_share(&share_id);
        }
        self.state().pending_join = None;
    }

    pub fn list(&self) -> Value {
        let state = self.state();
        json!({
            "shares": state.owned.values().map(Owner::state).collect::<Vec<_>>(),
            "viewing": state.joined.values().map(Viewer::state).collect::<Vec<_>>(),
        })
    }
}
