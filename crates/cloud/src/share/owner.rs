//! The owner side of a share: the terminal lives here, every frame is sealed
//! here, and only keystrokes from the member this app granted the keyboard
//! to ever reach the terminal.

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::frame::{self, ShareKey};
use super::socket::{self, ConnectError};
use super::{
    Link, ShareService, State, as_members, int_field, is_member, member_id_or_null, parse_control,
    remove_member, upsert_member,
};
use crate::account;
use crate::api::Method;
use crate::record::random_bytes;

pub struct Owner {
    link: Link,
    session_id: String,
    kind: String,
    join_link: String,
    max_viewers: Value,
    expires_at: Value,
    /// Who this app has handed the keyboard to. Not a copy of what the relay
    /// says; the relay's version is reconciled against this one.
    granted: Option<i64>,
}

impl Owner {
    pub fn state(&self) -> Value {
        json!({
            "sessionId": self.session_id,
            "shareId": self.link.share_id,
            "link": self.join_link,
            "status": self.link.status,
            "error": self.link.error,
            "members": self.link.members,
            "baton": self.granted,
            "maxViewers": self.max_viewers,
            "expiresAt": self.expires_at,
        })
    }

    fn send_size(&mut self, cols: u32, rows: u32) {
        let payload = json!({ "cols": cols, "rows": rows }).to_string();
        self.link.send_frames(frame::SIZE, payload.as_bytes());
    }

    /// Says over every channel there is that this share is over: `stop`,
    /// plus a kick per member so nobody waits out the relay's grace period
    /// watching a terminal that has gone.
    fn evict_all(&self) {
        for member in &self.link.members {
            let id = member.get("id").and_then(Value::as_i64);
            if let Some(id) = id.filter(|id| *id != 0) {
                self.link
                    .send_control(json!({ "type": "kick", "member_id": id }));
            }
        }
        self.link.send_control(json!({ "type": "stop" }));
    }

    /// Squares the relay's account of who is typing with this app's own. A
    /// relay taking the keyboard away is believed; a relay handing it out is
    /// corrected. Returns whether this app's own view moved.
    fn reconcile_baton(&mut self, claimed: Option<i64>) -> bool {
        if claimed == self.granted {
            return false;
        }
        if claimed.is_none() {
            self.granted = None;
            return true;
        }
        match self.granted {
            None => self.link.send_control(json!({ "type": "revoke_control" })),
            Some(id) => self
                .link
                .send_control(json!({ "type": "grant_control", "member_id": id })),
        }
        false
    }
}

fn current<'a>(state: &'a mut State, session_id: &str, token: u64) -> Option<&'a mut Owner> {
    state
        .owned
        .get_mut(session_id)
        .filter(|o| o.link.token == token && !o.link.dead)
}

impl ShareService {
    fn emit_owner(&self, owner: &Owner) {
        self.notify("share:owner", owner.state());
    }

    /// Opens a share for a terminal that is already running.
    pub async fn start_share(&self, session_id: String, kind: String) -> Result<Value, String> {
        enum Next {
            Done(Value),
            Wait(watch::Receiver<Option<Result<Value, String>>>),
            Create(watch::Sender<Option<Result<Value, String>>>),
        }
        let next = {
            let mut state = self.state();
            if let Some(existing) = state.owned.get(&session_id) {
                Next::Done(existing.state())
            } else if let Some(receiver) = state.starting.get(&session_id) {
                Next::Wait(receiver.clone())
            } else {
                // Without this a second call would open a second share and
                // orphan the first: live, streaming, and unrevocable.
                let (sender, receiver) = watch::channel(None);
                state.starting.insert(session_id.clone(), receiver);
                Next::Create(sender)
            }
        };
        match next {
            Next::Done(snapshot) => Ok(snapshot),
            Next::Create(sender) => {
                let result = self.create_share(&session_id, &kind).await;
                self.state().starting.remove(&session_id);
                let _ = sender.send(Some(result.clone()));
                result
            }
            Next::Wait(mut receiver) => loop {
                if let Some(result) = receiver.borrow().clone() {
                    return result;
                }
                if receiver.changed().await.is_err() {
                    return Err("The share could not be started".into());
                }
            },
        }
    }

    async fn create_share(&self, session_id: &str, kind: &str) -> Result<Value, String> {
        let account = self
            .0
            .sync
            .account()
            .ok_or_else(|| "Sign in to share a terminal".to_owned())?;
        let created = self
            .0
            .sync
            .api(Method::Post, "/v1/share", Some(&account.token), None)
            .await
            .map_err(|e| e.message)?;
        let share_id = created
            .get("share_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "The share server sent a malformed reply".to_owned())?
            .to_owned();
        let key: ShareKey = zeroize::Zeroizing::new(random_bytes::<{ frame::KEY_BYTES }>()?);
        let join_link = format!(
            "{}/join#s={share_id}&k={}",
            self.0.sync.urls().api_url,
            account::base64url(key.as_ref())
        );
        let token = self.next_token();
        let owner = Owner {
            link: Link::new(token, share_id, key, Some(0)),
            session_id: session_id.to_owned(),
            kind: kind.to_owned(),
            join_link,
            max_viewers: created.get("max_viewers").cloned().unwrap_or(Value::Null),
            expires_at: created.get("expires_at").cloned().unwrap_or(Value::Null),
            granted: None,
        };
        let snapshot = owner.state();
        self.state().owned.insert(session_id.to_owned(), owner);
        let service = self.clone();
        let session = session_id.to_owned();
        self.0
            .runtime
            .spawn(async move { service.run_owner(session, token).await });
        Ok(snapshot)
    }

    async fn run_owner(self, session_id: String, token: u64) {
        loop {
            let Some(account) = self.0.sync.account() else {
                let mut state = self.state();
                if let Some(owner) = current(&mut state, &session_id, token) {
                    owner.link.status = "error".into();
                    owner.link.error = Some("Signed out".into());
                    self.emit_owner(owner);
                }
                return;
            };
            let share_id = {
                let mut state = self.state();
                match current(&mut state, &session_id, token) {
                    Some(owner) => owner.link.share_id.clone(),
                    None => return,
                }
            };
            let connected = match self.socket_url(&share_id, true) {
                Ok(url) => socket::connect(&url, &account.token).await,
                Err(err) => Err(ConnectError::Other(err)),
            };
            if let Ok(socket) = connected {
                let (sender, receiver) = mpsc::unbounded_channel();
                {
                    let mut state = self.state();
                    let size = state.sizes.get(&session_id).copied();
                    let Some(owner) = current(&mut state, &session_id, token) else {
                        return;
                    };
                    owner.link.outbound = Some(sender);
                    owner.link.attempt = 0;
                    owner.link.status = "live".into();
                    owner.link.error = None;
                    self.emit_owner(owner);
                    if let Some((cols, rows)) = size {
                        owner.send_size(cols, rows);
                    }
                }
                let me = self.clone();
                let session = session_id.clone();
                let closed = socket::pump(socket, receiver, move |binary, data| {
                    me.on_owner_message(&session, token, binary, &data);
                })
                .await;
                let mut state = self.state();
                let Some(owner) = current(&mut state, &session_id, token) else {
                    return;
                };
                owner.link.outbound = None;
                // 4000-4005 are the relay's own verdicts: the share is gone.
                if (4000..=4005).contains(&closed.code) {
                    let reason = if closed.reason.is_empty() {
                        "closed".into()
                    } else {
                        closed.reason
                    };
                    self.finish_share_locked(&mut state, &session_id, &reason, false);
                    return;
                }
            }
            let delay = {
                let mut state = self.state();
                let Some(owner) = current(&mut state, &session_id, token) else {
                    return;
                };
                match Self::reconnect_delay(owner.link.attempt) {
                    None => {
                        self.finish_share_locked(&mut state, &session_id, "unreachable", false);
                        return;
                    }
                    Some(delay) => {
                        owner.link.attempt += 1;
                        owner.link.status = "reconnecting".into();
                        self.emit_owner(owner);
                        delay
                    }
                }
            };
            tokio::time::sleep(delay).await;
        }
    }

    fn on_owner_message(&self, session_id: &str, token: u64, binary: bool, data: &[u8]) {
        if binary {
            let input = {
                let mut state = self.state();
                let Some(owner) = current(&mut state, session_id, token) else {
                    return;
                };
                let Some(opened) = owner.link.unseal(data) else {
                    return;
                };
                // Whose keystrokes reach the shell is this app's decision.
                if opened.kind != frame::INPUT || owner.granted != Some(i64::from(opened.member_id))
                {
                    return;
                }
                (
                    owner.kind.clone(),
                    String::from_utf8_lossy(&opened.plaintext).into_owned(),
                )
            };
            (self.0.terminal)(&input.0, session_id, &input.1);
            return;
        }
        let Some(message) = parse_control(data) else {
            return;
        };
        let mut state = self.state();
        let size = state.sizes.get(session_id).copied();
        let Some(owner) = current(&mut state, session_id, token) else {
            return;
        };
        match message["type"].as_str().unwrap_or_default() {
            "welcome" => {
                let expires = message.get("expires_at");
                let expires_ok = expires.is_none_or(|e| e.is_null() || e.is_string());
                let (Some(max_viewers), Some(baton), true) = (
                    int_field(&message, "max_viewers"),
                    member_id_or_null(message.get("baton")),
                    expires_ok,
                ) else {
                    return;
                };
                let Some(members) = message.get("members").and_then(as_members) else {
                    return;
                };
                owner.link.members = members;
                owner.max_viewers = json!(max_viewers);
                owner.expires_at = expires.cloned().unwrap_or(Value::Null);
                // A reconnect lands here; the relay may have forgotten who
                // was typing.
                owner.reconcile_baton(baton);
                self.emit_owner(owner);
            }
            "joined" => {
                let Some(member) = message.get("member").filter(|m| is_member(m)) else {
                    return;
                };
                owner.link.members = upsert_member(&owner.link.members, member);
                self.emit_owner(owner);
                self.notify(
                    "share:event",
                    json!({ "kind": "joined", "sessionId": session_id, "member": member }),
                );
                if let Some((cols, rows)) = size {
                    owner.send_size(cols, rows);
                }
            }
            "left" => {
                let Some(id) = int_field(&message, "member_id") else {
                    return;
                };
                let gone = owner
                    .link
                    .members
                    .iter()
                    .find(|m| m.get("id").and_then(Value::as_i64) == Some(id))
                    .cloned();
                owner.link.members = remove_member(&owner.link.members, id);
                if owner.granted == Some(id) {
                    owner.granted = None;
                }
                self.emit_owner(owner);
                if let Some(member) = gone {
                    self.notify(
                        "share:event",
                        json!({ "kind": "left", "sessionId": session_id, "member": member }),
                    );
                }
            }
            "baton" => {
                let Some(holder) = member_id_or_null(message.get("holder")) else {
                    return;
                };
                if owner.reconcile_baton(holder) {
                    self.emit_owner(owner);
                }
            }
            "control_requested" => {
                let Some(id) = int_field(&message, "member_id") else {
                    return;
                };
                let member = owner
                    .link
                    .members
                    .iter()
                    .find(|m| m.get("id").and_then(Value::as_i64) == Some(id))
                    .cloned()
                    .unwrap_or(Value::Null);
                self.notify(
                    "share:event",
                    json!({ "kind": "control_requested", "sessionId": session_id, "member": member }),
                );
            }
            "typing" => {
                let Some(id) = int_field(&message, "member_id") else {
                    return;
                };
                self.notify(
                    "share:event",
                    json!({ "kind": "typing", "sessionId": session_id, "memberId": id }),
                );
            }
            "closed" => {
                let reason = match message.get("reason") {
                    None => None,
                    Some(Value::String(reason)) => Some(reason.clone()),
                    Some(_) => return,
                };
                self.finish_share_locked(
                    &mut state,
                    session_id,
                    reason.as_deref().unwrap_or(""),
                    false,
                );
            }
            _ => {}
        }
    }

    /// Removes a share and tells the renderer it ended. Returns its id so the
    /// caller can also delete it at the relay.
    pub(super) fn finish_share_locked(
        &self,
        state: &mut State,
        session_id: &str,
        reason: &str,
        evict: bool,
    ) -> Option<String> {
        let mut owner = state.owned.remove(session_id)?;
        if evict {
            owner.evict_all();
        }
        owner.link.retire(reason);
        let reason = (!reason.is_empty()).then_some(reason);
        self.notify(
            "share:owner",
            json!({
                "sessionId": session_id,
                "shareId": owner.link.share_id,
                "status": "ended",
                "reason": reason,
                "members": [],
                "baton": null,
            }),
        );
        Some(owner.link.share_id)
    }

    /// Terminal output on its way to viewers. Called for every session;
    /// only shared ones cost anything.
    pub fn publish_output(&self, session_id: &str, data: &str) {
        if data.is_empty() {
            return;
        }
        if let Some(owner) = self.state().owned.get_mut(session_id) {
            owner.link.send_frames(frame::OUTPUT, data.as_bytes());
        }
    }

    /// Every terminal's size is remembered, shared or not, so a share that
    /// starts later can tell its first viewer straight away.
    pub fn publish_size(&self, session_id: &str, cols: u32, rows: u32) {
        let mut state = self.state();
        state.sizes.insert(session_id.to_owned(), (cols, rows));
        if let Some(owner) = state.owned.get_mut(session_id) {
            owner.send_size(cols, rows);
        }
    }

    fn with_owner(&self, session_id: &str, work: impl FnOnce(&mut Owner)) {
        let mut state = self.state();
        if let Some(owner) = state.owned.get_mut(session_id) {
            work(owner);
            self.emit_owner(owner);
        }
    }

    pub fn grant_control(&self, session_id: &str, member_id: i64) {
        self.with_owner(session_id, |owner| {
            owner.granted = Some(member_id);
            owner
                .link
                .send_control(json!({ "type": "grant_control", "member_id": member_id }));
        });
    }

    pub fn revoke_control(&self, session_id: &str) {
        self.with_owner(session_id, |owner| {
            owner.granted = None;
            owner.link.send_control(json!({ "type": "revoke_control" }));
        });
    }

    pub fn kick(&self, session_id: &str, member_id: i64) {
        self.with_owner(session_id, |owner| {
            if owner.granted == Some(member_id) {
                owner.granted = None;
            }
            owner
                .link
                .send_control(json!({ "type": "kick", "member_id": member_id }));
        });
    }

    /// Ends a share from this side and tells the relay to drop everyone.
    pub async fn stop_share(&self, session_id: &str) -> Value {
        let share_id = {
            let mut state = self.state();
            self.finish_share_locked(&mut state, session_id, "stopped", true)
        };
        if let Some(share_id) = share_id {
            self.delete_share(&share_id).await;
        }
        json!({ "ok": true })
    }

    /// The terminal closed: end its share now. There is nothing left to
    /// watch.
    pub fn on_session_closed(&self, session_id: &str) {
        let shared = {
            let mut state = self.state();
            state.sizes.remove(session_id);
            state.owned.contains_key(session_id)
        };
        if shared {
            let service = self.clone();
            let session = session_id.to_owned();
            self.0
                .runtime
                .spawn(async move { service.stop_share(&session).await });
        }
    }
}
