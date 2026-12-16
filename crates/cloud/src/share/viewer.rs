//! The viewer side: watching someone else's terminal, typing into it only
//! while they have handed over the keyboard.

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::frame::{self, ShareKey};
use super::socket::{self, ConnectError};
use super::{
    Link, ShareService, State, as_members, int_field, is_member, member_id_or_null, parse_control,
    remove_member, upsert_member,
};
use crate::sync::now_ms;

/// A join link waits this long to be answered before it is dropped.
const PENDING_JOIN_TTL_MS: i64 = 5 * 60 * 1000;
/// The far end re-arms a 1.5s "still typing" marker; saying it more often
/// than this is work nobody sees.
const TYPING_PING: Duration = Duration::from_millis(1200);
const SHARE_ID_TAIL: usize = 22;
const KEY_TEXT_LEN: usize = 43;

pub(super) struct PendingJoin {
    share_id: String,
    key: ShareKey,
    expires_at: i64,
}

pub struct Viewer {
    link: Link,
    baton: Option<i64>,
    size: Option<(i64, i64)>,
    out_seq: u64,
    last_typing_ping: Option<Instant>,
}

impl Viewer {
    pub fn state(&self) -> Value {
        let member_id = self.link.member_id.map(i64::from);
        json!({
            "shareId": self.link.share_id,
            "status": self.link.status,
            "error": self.link.error,
            "members": self.link.members,
            "baton": self.baton,
            "memberId": member_id,
            "size": self.size.map(|(cols, rows)| json!({ "cols": cols, "rows": rows })),
            "canType": self.baton.is_some() && self.baton == member_id,
        })
    }
}

fn link_chars(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_share_id(share_id: &str) -> bool {
    share_id
        .strip_prefix("shr_")
        .is_some_and(|tail| tail.len() == SHARE_ID_TAIL && link_chars(tail))
}

fn decode_key(raw: &str) -> Option<ShareKey> {
    if raw.len() != KEY_TEXT_LEN || !link_chars(raw) {
        return None;
    }
    let bytes = zeroize::Zeroizing::new(B64URL.decode(raw).ok()?);
    let mut key = zeroize::Zeroizing::new([0u8; frame::KEY_BYTES]);
    if bytes.len() != frame::KEY_BYTES {
        return None;
    }
    key.copy_from_slice(&bytes);
    Some(key)
}

pub fn close_reason(code: u16, reason: &str) -> String {
    match code {
        4001 => "You have been removed from this terminal by the owner.".into(),
        4002 => "This terminal has reached its maximum number of viewers.".into(),
        4003 => "The network connection was lost.".into(),
        4005 => "The owner has disconnected.".into(),
        _ if reason == "expired" => "The share expired.".into(),
        _ => "The owner has ended the sharing session.".into(),
    }
}

fn current<'a>(state: &'a mut State, share_id: &str, token: u64) -> Option<&'a mut Viewer> {
    state
        .joined
        .get_mut(share_id)
        .filter(|v| v.link.token == token && !v.link.dead)
}

impl ShareService {
    fn emit_viewer(&self, viewer: &Viewer) {
        self.notify("share:viewer", viewer.state());
    }

    /// Handles `sshclient://join?s=...&k=...`. A protocol handler fires for
    /// any page the user visits, so arriving here is not consent: the link
    /// is parked and the app asks. Only [`ShareService::accept_invite`] opens
    /// a terminal.
    pub fn handle_join_link(&self, raw_url: &str) {
        let Ok(url) = url::Url::parse(raw_url) else {
            return;
        };
        if url.scheme() != "sshclient" || url.host_str() != Some("join") {
            return;
        }
        let param = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default()
        };
        let share_id = param("s");
        let key = decode_key(&param("k")).filter(|_| valid_share_id(&share_id));
        let Some(key) = key else {
            self.notify("share:invite", json!({ "status": "invalid" }));
            return;
        };
        self.state().pending_join = Some(PendingJoin {
            share_id,
            key,
            expires_at: now_ms() + PENDING_JOIN_TTL_MS,
        });
        self.offer_pending_join();
    }

    /// Puts a parked invite to the user in terms the app can act on now: a
    /// link can land before the vault is open or an account is linked.
    pub fn offer_pending_join(&self) {
        let mut state = self.state();
        let Some(pending) = &state.pending_join else {
            return;
        };
        if pending.expires_at < now_ms() {
            state.pending_join = None;
            return;
        }
        let share_id = pending.share_id.clone();
        let status = if !self.0.sync.is_unlocked() {
            "needs-unlock"
        } else if self.0.sync.account().is_none() {
            "needs-sign-in"
        } else if state.joined.contains_key(&share_id) {
            state.pending_join = None;
            "joined"
        } else {
            "confirm"
        };
        self.notify(
            "share:invite",
            json!({ "status": status, "shareId": share_id }),
        );
    }

    /// The user said yes: the only way into joining a share.
    pub fn accept_invite(&self, share_id: &str) -> Value {
        let key = {
            let mut state = self.state();
            match &state.pending_join {
                Some(p) if p.share_id == share_id => {}
                _ => return json!({ "ok": false }),
            }
            if state
                .pending_join
                .as_ref()
                .is_some_and(|p| p.expires_at < now_ms())
            {
                state.pending_join = None;
                return json!({ "ok": false });
            }
            if !self.0.sync.is_unlocked() || self.0.sync.account().is_none() {
                return json!({ "ok": false });
            }
            state.pending_join.take().map(|p| p.key)
        };
        if let Some(key) = key {
            self.join_share(share_id, key);
        }
        json!({ "ok": true })
    }

    /// The user said no, or closed the invite.
    pub fn decline_invite(&self) -> Value {
        self.state().pending_join = None;
        json!({ "ok": true })
    }

    fn join_share(&self, share_id: &str, key: ShareKey) {
        let token = self.next_token();
        {
            let mut state = self.state();
            if !state.joined.contains_key(share_id) {
                state.joined.insert(
                    share_id.to_owned(),
                    Viewer {
                        link: Link::new(token, share_id.to_owned(), key, None),
                        baton: None,
                        size: None,
                        out_seq: 0,
                        last_typing_ping: None,
                    },
                );
            } else {
                drop(state);
                self.notify(
                    "share:invite",
                    json!({ "status": "joined", "shareId": share_id }),
                );
                return;
            }
        }
        self.notify(
            "share:invite",
            json!({ "status": "joined", "shareId": share_id }),
        );
        let service = self.clone();
        let share = share_id.to_owned();
        self.0
            .runtime
            .spawn(async move { service.run_viewer(share, token).await });
    }

    async fn run_viewer(self, share_id: String, token: u64) {
        loop {
            let Some(account) = self.0.sync.account() else {
                let mut state = self.state();
                if let Some(viewer) = current(&mut state, &share_id, token) {
                    viewer.link.status = "error".into();
                    viewer.link.error = Some("Signed out".into());
                    self.emit_viewer(viewer);
                }
                return;
            };
            let connected = match self.socket_url(&share_id, false) {
                Ok(url) => socket::connect(&url, &account.token).await,
                Err(err) => Err(ConnectError::Other(err)),
            };
            match connected {
                Ok(socket) => {
                    let (sender, receiver) = mpsc::unbounded_channel();
                    {
                        let mut state = self.state();
                        let Some(viewer) = current(&mut state, &share_id, token) else {
                            return;
                        };
                        viewer.link.outbound = Some(sender);
                        viewer.link.attempt = 0;
                        viewer.link.status = "watching".into();
                        viewer.link.error = None;
                        self.emit_viewer(viewer);
                    }
                    let me = self.clone();
                    let share = share_id.clone();
                    let closed = socket::pump(socket, receiver, move |binary, data| {
                        me.on_viewer_message(&share, token, binary, &data);
                    })
                    .await;
                    {
                        let mut state = self.state();
                        let Some(viewer) = current(&mut state, &share_id, token) else {
                            return;
                        };
                        viewer.link.outbound = None;
                    }
                    if (4000..=4005).contains(&closed.code) {
                        self.end_viewer(
                            &share_id,
                            token,
                            &close_reason(closed.code, &closed.reason),
                        );
                        return;
                    }
                }
                // The handshake was refused outright: say why and take the
                // tab away rather than leave it watching nothing.
                Err(ConnectError::Refused(status)) => {
                    let reason = match status {
                        409 => close_reason(4002, ""),
                        404 => "That share has ended".into(),
                        other => format!("Could not join ({other})"),
                    };
                    self.end_viewer(&share_id, token, &reason);
                    return;
                }
                Err(ConnectError::Other(_)) => {}
            }
            let delay = {
                let mut state = self.state();
                let Some(viewer) = current(&mut state, &share_id, token) else {
                    return;
                };
                match Self::reconnect_delay(viewer.link.attempt) {
                    Some(delay) => {
                        viewer.link.attempt += 1;
                        viewer.link.status = "reconnecting".into();
                        self.emit_viewer(viewer);
                        Some(delay)
                    }
                    None => None,
                }
            };
            match delay {
                Some(delay) => tokio::time::sleep(delay).await,
                None => {
                    self.end_viewer(&share_id, token, "Lost contact with the share");
                    return;
                }
            }
        }
    }

    fn on_viewer_message(&self, share_id: &str, token: u64, binary: bool, data: &[u8]) {
        let mut state = self.state();
        let Some(viewer) = current(&mut state, share_id, token) else {
            return;
        };
        if binary {
            // Only the owner may describe the terminal.
            let Some(opened) = viewer.link.unseal(data).filter(|o| o.member_id == 0) else {
                return;
            };
            if opened.kind == frame::OUTPUT {
                viewer.out_seq += 1;
                self.notify(
                    "share:data",
                    json!({
                        "sessionId": share_id,
                        "data": String::from_utf8_lossy(&opened.plaintext),
                        "seq": viewer.out_seq,
                    }),
                );
            } else if opened.kind == frame::SIZE
                && let Ok(size) = serde_json::from_slice::<Value>(&opened.plaintext)
                && let (Some(cols), Some(rows)) =
                    (int_field(&size, "cols"), int_field(&size, "rows"))
            {
                viewer.size = Some((cols, rows));
                self.notify(
                    "share:size",
                    json!({ "sessionId": share_id, "cols": cols, "rows": rows }),
                );
                self.emit_viewer(viewer);
            }
            return;
        }
        let Some(message) = parse_control(data) else {
            return;
        };
        match message["type"].as_str().unwrap_or_default() {
            "welcome" => {
                let (Some(member_id), Some(baton)) = (
                    int_field(&message, "member_id").and_then(|id| u16::try_from(id).ok()),
                    member_id_or_null(message.get("baton")),
                ) else {
                    return;
                };
                let Some(members) = message.get("members").and_then(as_members) else {
                    return;
                };
                viewer.link.member_id = Some(member_id);
                viewer.link.members = members;
                viewer.baton = baton;
                self.emit_viewer(viewer);
            }
            "joined" => {
                let Some(member) = message.get("member").filter(|m| is_member(m)) else {
                    return;
                };
                viewer.link.members = upsert_member(&viewer.link.members, member);
                self.emit_viewer(viewer);
            }
            "left" => {
                let Some(id) = int_field(&message, "member_id") else {
                    return;
                };
                viewer.link.members = remove_member(&viewer.link.members, id);
                self.emit_viewer(viewer);
            }
            "baton" => {
                let Some(holder) = member_id_or_null(message.get("holder")) else {
                    return;
                };
                viewer.baton = holder;
                self.emit_viewer(viewer);
                let mine = holder.is_some() && holder == viewer.link.member_id.map(i64::from);
                self.notify(
                    "share:event",
                    json!({ "kind": "baton", "sessionId": share_id, "memberId": holder, "mine": mine }),
                );
            }
            "typing" => {
                let Some(id) = int_field(&message, "member_id") else {
                    return;
                };
                self.notify(
                    "share:event",
                    json!({ "kind": "typing", "sessionId": share_id, "memberId": id }),
                );
            }
            "closed" => {
                let reason = match message.get("reason") {
                    None => String::new(),
                    Some(Value::String(reason)) => reason.clone(),
                    Some(_) => return,
                };
                drop(state);
                self.end_viewer(share_id, token, &close_reason(4000, &reason));
            }
            _ => {}
        }
    }

    fn send_to_viewer(&self, share_id: &str, message: Value) {
        if let Some(viewer) = self.state().joined.get(share_id) {
            viewer.link.send_control(message);
        }
    }

    pub fn request_control(&self, share_id: &str) {
        self.send_to_viewer(share_id, json!({ "type": "request_control" }));
    }

    /// Hands the keyboard back without waiting to be asked.
    pub fn release_control(&self, share_id: &str) {
        self.send_to_viewer(share_id, json!({ "type": "revoke_control" }));
    }

    pub fn send_input(&self, share_id: &str, data: &str) {
        let mut state = self.state();
        let Some(viewer) = state.joined.get_mut(share_id) else {
            return;
        };
        let holds_keyboard =
            viewer.baton.is_some() && viewer.baton == viewer.link.member_id.map(i64::from);
        if !viewer.link.is_open() || data.is_empty() || !holds_keyboard {
            return;
        }
        viewer.link.send_frames(frame::INPUT, data.as_bytes());
        let due = viewer
            .last_typing_ping
            .is_none_or(|last| last.elapsed() >= TYPING_PING);
        if due {
            viewer.last_typing_ping = Some(Instant::now());
            viewer.link.send_control(json!({ "type": "typing" }));
        }
    }

    /// Leaves a share because the user closed its tab.
    pub fn leave_share(&self, share_id: &str) -> Value {
        let removed = self.state().joined.remove(share_id);
        if let Some(mut viewer) = removed {
            viewer.link.retire("left");
            // The renderer keys viewer tabs off this.
            self.notify(
                "share:closed",
                json!({ "sessionId": share_id, "reason": null }),
            );
        }
        json!({ "ok": true })
    }

    /// The share went away on its own: say why.
    fn end_viewer(&self, share_id: &str, token: u64, reason: &str) {
        let removed = {
            let mut state = self.state();
            match state.joined.get(share_id) {
                Some(viewer) if viewer.link.token == token => state.joined.remove(share_id),
                _ => None,
            }
        };
        if let Some(mut viewer) = removed {
            viewer.link.retire("ended");
            self.notify(
                "share:closed",
                json!({ "sessionId": share_id, "reason": reason }),
            );
        }
    }

    /// What a freshly mounted viewer tab needs to draw itself.
    pub fn viewer_attach(&self, share_id: &str) -> Value {
        let state = self.state();
        let Some(viewer) = state.joined.get(share_id) else {
            return json!({ "missing": true });
        };
        let mut out = viewer.state();
        out["backlog"] = json!("");
        out["lastSeq"] = json!(viewer.out_seq);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_links_are_validated_like_share_js() {
        assert!(valid_share_id("shr_abcdefghijklmnopqrstuv"));
        assert!(!valid_share_id("shr_short"));
        assert!(!valid_share_id("xyz_abcdefghijklmnopqrstuv"));
        assert!(!valid_share_id("shr_abcdefghijklmnopqrst/v"));
        let key = B64URL.encode([5u8; 32]);
        assert!(decode_key(&key).is_some());
        assert!(decode_key(&key[..42]).is_none());
        assert!(decode_key(&format!("{}!", &key[..42])).is_none());
    }

    #[test]
    fn close_codes_explain_themselves() {
        assert_eq!(
            close_reason(4001, ""),
            "You have been removed from this terminal by the owner."
        );
        assert_eq!(close_reason(4000, "expired"), "The share expired.");
        assert_eq!(
            close_reason(4000, ""),
            "The owner has ended the sharing session."
        );
    }
}
