//! Terminal sharing end to end: two devices, a real WebSocket relay on
//! 127.0.0.1, and the relay behaving badly where it matters.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cloud::api::{ApiRequest, BoxFuture, HttpReply, Method, Transport};
use cloud::{ShareService, SyncHooks, SyncService, Urls};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use vault::Vault;

const SHARE_ID: &str = "shr_abcdefghijklmnopqrstuv";
type Peer = mpsc::UnboundedSender<Message>;

#[derive(Default)]
struct Room {
    owner: Option<Peer>,
    viewers: HashMap<i64, Peer>,
    next_id: i64,
    baton: Option<i64>,
}

fn text(value: Value) -> Message {
    Message::text(value.to_string())
}

fn close(code: u16) -> Message {
    Message::Close(Some(CloseFrame {
        code: code.into(),
        reason: "".into(),
    }))
}

/// A relay that routes like the real one, except that it hands out the
/// keyboard to anyone who asks and forwards every viewer frame to the owner:
/// the owner's own checks are all that stand in the way.
async fn start_relay() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let room = Arc::new(Mutex::new(Room {
        next_id: 1,
        ..Room::default()
    }));
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let room = room.clone();
            tokio::spawn(async move {
                let mut path = String::new();
                let socket = tokio_tungstenite::accept_hdr_async(
                    stream,
                    |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                        path = req.uri().to_string();
                        assert!(req.headers().contains_key("authorization"));
                        Ok(resp)
                    },
                )
                .await
                .unwrap();
                serve(socket, &path, room).await;
            });
        }
    });
    format!("http://{addr}")
}

async fn serve(
    socket: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    path: &str,
    room: Arc<Mutex<Room>>,
) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
    tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            let closing = matches!(message, Message::Close(_));
            let _ = sink.send(message).await;
            if closing {
                break;
            }
        }
    });
    let is_owner = path.contains("role=owner");
    let me = {
        let mut room = room.lock().unwrap();
        if is_owner {
            room.owner = Some(tx.clone());
            let _ = tx.send(text(json!({
                "type": "welcome", "max_viewers": 5, "baton": room.baton,
                "members": [{ "id": 0, "name": "owner" }], "expires_at": null
            })));
            0
        } else {
            let id = room.next_id;
            room.next_id += 1;
            room.viewers.insert(id, tx.clone());
            let _ = tx.send(text(json!({
                "type": "welcome", "member_id": id, "baton": room.baton,
                "members": [{ "id": 0, "name": "owner" }, { "id": id, "name": "demo" }]
            })));
            if let Some(owner) = &room.owner {
                let _ = owner.send(text(
                    json!({ "type": "joined", "member": { "id": id, "name": "demo" } }),
                ));
            }
            id
        }
    };
    while let Some(Ok(message)) = stream.next().await {
        let mut room = room.lock().unwrap();
        match message {
            Message::Binary(bytes) if is_owner => {
                for viewer in room.viewers.values() {
                    let _ = viewer.send(Message::binary(bytes.clone()));
                }
            }
            Message::Binary(bytes) => {
                if let Some(owner) = &room.owner {
                    let _ = owner.send(Message::binary(bytes));
                }
            }
            Message::Text(raw) => {
                let message: Value = serde_json::from_str(&raw).unwrap();
                let broadcast_baton = |room: &Room| {
                    let baton = text(json!({ "type": "baton", "holder": room.baton }));
                    room.owner
                        .iter()
                        .chain(room.viewers.values())
                        .for_each(|p| {
                            let _ = p.send(baton.clone());
                        });
                };
                match (is_owner, message["type"].as_str().unwrap()) {
                    (true, "grant_control") => {
                        room.baton = message["member_id"].as_i64();
                        broadcast_baton(&room);
                    }
                    (_, "revoke_control") => {
                        room.baton = None;
                        broadcast_baton(&room);
                    }
                    (true, "kick") => {
                        let id = message["member_id"].as_i64().unwrap();
                        if let Some(viewer) = room.viewers.remove(&id) {
                            let _ = viewer.send(close(4001));
                        }
                    }
                    (true, "stop") => {
                        for (_, viewer) in room.viewers.drain() {
                            let _ = viewer.send(close(4000));
                        }
                    }
                    (false, "request_control") => {
                        // Misbehaving: grants without asking the owner.
                        room.baton = Some(me);
                        broadcast_baton(&room);
                    }
                    (false, "typing") => {
                        if let Some(owner) = &room.owner {
                            let _ = owner.send(text(json!({ "type": "typing", "member_id": me })));
                        }
                    }
                    _ => {}
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
}

#[derive(Default)]
struct ShareApi(Mutex<Vec<(Method, String)>>);

impl Transport for ShareApi {
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<HttpReply, String>> {
        self.0
            .lock()
            .unwrap()
            .push((request.method, request.url.clone()));
        let json = match (request.method, request.url.ends_with("/v1/share")) {
            (Method::Post, true) => {
                json!({ "share_id": SHARE_ID, "max_viewers": 5, "expires_at": null })
            }
            _ => json!({}),
        };
        Box::pin(async move { Ok(HttpReply { status: 200, json }) })
    }
}

type Log = Arc<Mutex<Vec<(String, Value)>>>;

struct Device {
    share: ShareService,
    vault: Arc<Mutex<Vault>>,
    api: Arc<ShareApi>,
    events: Log,
    typed: Arc<Mutex<Vec<String>>>,
}

fn device(api_url: &str, token: &str) -> Device {
    let mut vault = Vault::open_in_memory().unwrap();
    vault.setup("correct horse battery").unwrap();
    vault
        .meta_set_secret(
            "sync.account",
            Some(&json!({ "token": token, "dek": "AAAA" })),
        )
        .unwrap();
    let vault = Arc::new(Mutex::new(vault));
    let api = Arc::new(ShareApi::default());
    let events: Log = Arc::default();
    let typed: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = events.clone();
    let notify: cloud::sync::Notify =
        Arc::new(move |channel, payload| log.lock().unwrap().push((channel.to_owned(), payload)));
    let sync = SyncService::new(
        vault.clone(),
        api.clone(),
        SyncHooks {
            notify: notify.clone(),
            open_url: Arc::new(|_| {}),
            device_name: "demo".into(),
        },
        Urls {
            api_url: api_url.into(),
            connect_url: api_url.into(),
        },
        tokio::runtime::Handle::current(),
    );
    let keys = typed.clone();
    let share = ShareService::new(
        sync,
        notify,
        Arc::new(move |kind, session, data| {
            keys.lock()
                .unwrap()
                .push(format!("{kind}:{session}:{data}"))
        }),
        tokio::runtime::Handle::current(),
    );
    Device {
        share,
        vault,
        api,
        events,
        typed,
    }
}

impl Device {
    async fn wait_for(&self, what: &str, check: impl Fn(&str, &Value) -> bool) -> Value {
        for _ in 0..200 {
            if let Some((_, payload)) = self
                .events
                .lock()
                .unwrap()
                .iter()
                .find(|(channel, payload)| check(channel, payload))
            {
                return payload.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "timed out waiting for {what}: {:#?}",
            self.events.lock().unwrap()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_terminal_streams_to_a_viewer_and_obeys_the_owner() {
    let api = start_relay().await;
    let owner = device(&api, "tok-owner");
    let viewer = device(&api, "tok-viewer");

    let started = owner
        .share
        .start_share("s1".into(), "ssh".into())
        .await
        .unwrap();
    let link = started["link"].as_str().unwrap().to_owned();
    assert!(link.starts_with(&format!("{api}/join#s={SHARE_ID}&k=")));
    owner
        .wait_for("owner live", |c, p| {
            c == "share:owner" && p["status"] == "live"
        })
        .await;
    owner.share.publish_size("s1", 80, 24);

    // A join link only asks; nothing connects until it is accepted.
    let fragment = link.split_once('#').unwrap().1;
    viewer
        .share
        .handle_join_link(&format!("sshclient://join?{fragment}"));
    viewer
        .wait_for("invite", |c, p| {
            c == "share:invite" && p["status"] == "confirm"
        })
        .await;
    assert_eq!(viewer.share.accept_invite(SHARE_ID), json!({ "ok": true }));
    viewer
        .wait_for("welcome", |c, p| c == "share:viewer" && p["memberId"] == 1)
        .await;
    owner
        .wait_for("joined", |c, p| c == "share:event" && p["kind"] == "joined")
        .await;
    viewer
        .wait_for("size", |c, p| c == "share:size" && p["cols"] == 80)
        .await;

    owner.share.publish_output("s1", "hello from the owner");
    let data = viewer
        .wait_for("output", |c, p| {
            c == "share:data" && p["sessionId"] == SHARE_ID
        })
        .await;
    assert_eq!(data["data"], "hello from the owner");

    // The relay hands the viewer the keyboard on its own say-so. The owner
    // takes it back, and nothing typed in between reaches the terminal.
    viewer.share.request_control(SHARE_ID);
    viewer
        .wait_for("fake baton", |c, p| {
            c == "share:event" && p["kind"] == "baton" && p["mine"] == true
        })
        .await;
    viewer.share.send_input(SHARE_ID, "rm -rf /\r");
    viewer
        .wait_for("baton revoked", |c, p| {
            c == "share:event" && p["kind"] == "baton" && p["memberId"].is_null()
        })
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        owner.typed.lock().unwrap().is_empty(),
        "ungranted input reached the terminal"
    );

    // Granted by the owner, input goes through.
    viewer.events.lock().unwrap().clear();
    owner.share.grant_control("s1", 1);
    viewer
        .wait_for("granted", |c, p| {
            c == "share:viewer" && p["canType"] == true
        })
        .await;
    viewer.share.send_input(SHARE_ID, "ls\r");
    for _ in 0..100 {
        if !owner.typed.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(*owner.typed.lock().unwrap(), ["ssh:s1:ls\r"]);

    assert_eq!(owner.share.stop_share("s1").await, json!({ "ok": true }));
    owner
        .wait_for("ended", |c, p| c == "share:owner" && p["status"] == "ended")
        .await;
    let closed = viewer.wait_for("closed", |c, _| c == "share:closed").await;
    // Stopping kicks every member by name first (as evictAll in share.js).
    assert_eq!(
        closed["reason"],
        "You have been removed from this terminal by the owner."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn invites_wait_for_unlock_and_reject_bad_links() {
    let api = start_relay().await;
    let viewer = device(&api, "tok-viewer");
    viewer
        .share
        .handle_join_link("sshclient://join?s=shr_bad&k=nope");
    viewer
        .wait_for("invalid", |c, p| {
            c == "share:invite" && p["status"] == "invalid"
        })
        .await;
    assert_eq!(
        viewer.share.accept_invite("shr_bad"),
        json!({ "ok": false })
    );
    assert_eq!(viewer.share.decline_invite(), json!({ "ok": true }));
    assert_eq!(
        viewer.share.viewer_attach(SHARE_ID),
        json!({ "missing": true })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn locking_the_vault_still_ends_shares_at_the_relay() {
    let api = start_relay().await;
    let owner = device(&api, "tok-owner");
    owner
        .share
        .start_share("s1".into(), "local".into())
        .await
        .unwrap();
    // The app's lock order: shares first, then the vault key goes.
    owner.share.on_vault_locked();
    owner.vault.lock().unwrap().lock();
    owner
        .wait_for("ended", |c, p| c == "share:owner" && p["status"] == "ended")
        .await;
    for _ in 0..50 {
        let deleted = owner.api.0.lock().unwrap().iter().any(|(method, url)| {
            *method == Method::Delete && url.ends_with(&format!("/v1/share/{SHARE_ID}"))
        });
        if deleted {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the share was never deleted at the relay");
}
