//! An in-memory sync server and a device (vault + sync service) to drive it.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use cloud::api::{ApiRequest, BoxFuture, HttpReply, Method, Transport};
use cloud::{SyncHooks, SyncService, Urls};
use serde_json::{Value, json};
use vault::Vault;

pub const PASSWORD: &str = "correct horse battery";

#[derive(Default)]
pub struct ServerState {
    crypto: Option<Value>,
    records: Vec<Value>,
    version: i64,
    page_size: usize,
    tokens: Vec<String>,
    revoked: bool,
    fail_put_crypto: bool,
    log: Vec<(Method, String)>,
}

#[derive(Clone)]
pub struct FakeServer(pub Arc<Mutex<ServerState>>);

fn reply(status: u16, json: Value) -> Result<HttpReply, String> {
    Ok(HttpReply { status, json })
}

impl FakeServer {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(ServerState {
            page_size: 100,
            ..ServerState::default()
        })))
    }

    pub fn set_page_size(&self, size: usize) {
        self.0.lock().unwrap().page_size = size;
    }

    pub fn crypto(&self) -> Option<Value> {
        self.0.lock().unwrap().crypto.clone()
    }

    pub fn live_records(&self, kind: &str) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .records
            .iter()
            .filter(|r| r["type"] == kind && r.get("deleted") != Some(&json!(true)))
            .cloned()
            .collect()
    }

    pub fn revoke_tokens(&self) {
        self.0.lock().unwrap().revoked = true;
    }

    pub fn fail_next_put_crypto(&self) {
        self.0.lock().unwrap().fail_put_crypto = true;
    }

    pub fn requests_to(&self, path: &str) -> usize {
        self.0
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|(_, p)| p.starts_with(path))
            .count()
    }

    fn handle(&self, request: ApiRequest) -> Result<HttpReply, String> {
        let path = request
            .url
            .strip_prefix("https://api.example.com")
            .expect("calls go to the configured API")
            .to_owned();
        let mut state = self.0.lock().unwrap();
        state.log.push((request.method, path.clone()));

        if path == "/v1/auth/device/complete" {
            let token = format!("tok-{}", state.tokens.len() + 1);
            state.tokens.push(token.clone());
            return reply(
                200,
                json!({ "token": token, "device_id": state.tokens.len(), "clerk_user_id": "user_demo" }),
            );
        }
        let authorised = request
            .token
            .as_ref()
            .is_some_and(|t| state.tokens.contains(t));
        if !authorised || state.revoked {
            return reply(401, json!({ "error": "unauthorized" }));
        }

        match (request.method, path.as_str()) {
            (Method::Post, "/v1/auth/device/signout") => reply(200, json!({})),
            (Method::Get, "/v1/crypto") => match &state.crypto {
                Some(crypto) => reply(200, crypto.clone()),
                None => reply(404, json!({ "error": "not found" })),
            },
            (Method::Put, "/v1/crypto") => {
                if std::mem::take(&mut state.fail_put_crypto) {
                    return reply(500, json!({}));
                }
                state.crypto = request.body;
                reply(200, json!({}))
            }
            (Method::Get, p) if p.starts_with("/v1/sync/records?since=") => {
                let since: i64 = p["/v1/sync/records?since=".len()..].parse().unwrap();
                let newer: Vec<Value> = state
                    .records
                    .iter()
                    .filter(|r| r["version"].as_i64().unwrap() > since)
                    .cloned()
                    .collect();
                let page: Vec<Value> = newer.iter().take(state.page_size).cloned().collect();
                reply(
                    200,
                    json!({
                        "records": page,
                        "has_more": newer.len() > state.page_size,
                        "latest_version": state.version,
                    }),
                )
            }
            (Method::Post, "/v1/sync/records") => {
                let mut results = Vec::new();
                for record in request.body.unwrap()["records"].as_array().unwrap() {
                    state.version += 1;
                    let version = state.version;
                    state
                        .records
                        .retain(|r| !(r["type"] == record["type"] && r["id"] == record["id"]));
                    let mut stored = record.clone();
                    stored["version"] = json!(version);
                    state.records.push(stored);
                    results.push(
                        json!({ "type": record["type"], "id": record["id"], "version": version }),
                    );
                }
                reply(
                    200,
                    json!({ "results": results, "latest_version": state.version }),
                )
            }
            _ => reply(404, json!({ "error": "no route" })),
        }
    }
}

impl Transport for FakeServer {
    fn send(&self, request: ApiRequest) -> BoxFuture<'_, Result<HttpReply, String>> {
        let outcome = self.handle(request);
        Box::pin(async move { outcome })
    }
}

pub struct Device {
    pub vault: Arc<Mutex<Vault>>,
    pub sync: SyncService,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    opened: Arc<Mutex<Vec<String>>>,
}

impl Device {
    pub fn new(server: &FakeServer, password: &str) -> Self {
        let mut vault = Vault::open_in_memory().unwrap();
        vault.setup(password).unwrap();
        let vault = Arc::new(Mutex::new(vault));
        let events = Arc::new(Mutex::new(Vec::new()));
        let opened = Arc::new(Mutex::new(Vec::new()));
        let (e, o) = (events.clone(), opened.clone());
        let hooks = SyncHooks {
            notify: Arc::new(move |channel, payload| {
                e.lock().unwrap().push((channel.to_owned(), payload))
            }),
            open_url: Arc::new(move |url| o.lock().unwrap().push(url.to_owned())),
            device_name: "demo device".into(),
        };
        let sync = SyncService::new(
            vault.clone(),
            Arc::new(server.clone()),
            hooks,
            Urls {
                api_url: "https://api.example.com".into(),
                connect_url: "https://connect.example.com/".into(),
            },
            tokio::runtime::Handle::current(),
        );
        Self {
            vault,
            sync,
            events,
            opened,
        }
    }

    pub async fn sign_in(&self) {
        self.sync.start_sign_in().unwrap();
        let url = url::Url::parse(self.opened.lock().unwrap().last().unwrap()).unwrap();
        let state = url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        self.sync
            .handle_deep_link(&format!("sshclient://signed-in?code=ok&state={state}"))
            .await;
    }

    pub fn events(&self) -> Vec<(String, Value)> {
        self.events.lock().unwrap().clone()
    }

    pub fn opened_urls(&self) -> Vec<String> {
        self.opened.lock().unwrap().clone()
    }

    fn with<T>(&self, work: impl FnOnce(&mut Vault) -> T) -> T {
        work(&mut self.vault.lock().unwrap())
    }

    pub fn save_host(&self, host: &str) {
        self.with(|v| {
            v.save_host(&json!({ "host": host, "port": 22, "username": "demo", "password": "pw", "label": host }))
                .unwrap()
        });
    }

    fn hosts(&self) -> Vec<Value> {
        self.with(|v| v.list_hosts().unwrap())
    }

    pub fn host_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .hosts()
            .iter()
            .map(|h| h["host"].as_str().unwrap().to_owned())
            .collect();
        names.sort();
        names
    }

    pub fn host_labels(&self) -> Vec<String> {
        self.hosts()
            .iter()
            .map(|h| h["label"].as_str().unwrap().to_owned())
            .collect()
    }

    pub fn host_id(&self, host: &str) -> String {
        self.hosts()
            .into_iter()
            .find(|h| h["host"] == host)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub fn rename_host(&self, id: &str, label: &str) {
        let mut host = self.hosts().into_iter().find(|h| h["id"] == id).unwrap();
        host["label"] = json!(label);
        self.with(|v| v.save_host(&host).unwrap());
    }

    pub fn delete_host(&self, id: &str) {
        self.with(|v| v.delete_host(id).unwrap());
    }

    pub fn trust(&self, host: &str, port: u16, fingerprint: &str) {
        self.with(|v| v.trust_host_key(host, port, fingerprint).unwrap());
    }

    pub fn save_snippet(&self, command: &str) {
        self.with(|v| {
            v.save_snippet(&json!({ "name": "demo", "command": command }))
                .unwrap()
        });
    }

    pub fn save_big_snippet(&self, size: usize) {
        self.save_snippet(&"x".repeat(size));
    }

    pub fn save_history(&self) {
        self.with(|v| {
            v.save_session_history(&json!({ "hostLabel": "demo", "data": "output" }))
                .unwrap()
        });
    }

    pub fn known_host_count(&self) -> usize {
        self.with(|v| v.list_known_hosts().unwrap().len())
    }

    pub fn snippet_count(&self) -> usize {
        self.with(|v| v.list_snippets().unwrap().len())
    }

    pub fn history_count(&self) -> usize {
        self.with(|v| v.list_session_history().unwrap().len())
    }

    pub fn relock_with(&self, password: &str) -> vault::Result<()> {
        self.with(|v| {
            v.lock();
            v.unlock(password)
        })
    }
}

/// Two devices on one account, both linked and idle.
pub async fn linked_pair(server: &FakeServer) -> (Device, Device) {
    let a = Device::new(server, PASSWORD);
    a.sign_in().await;
    let b = Device::new(server, "another master password");
    b.sign_in().await;
    b.sync
        .complete_crypto_with_password(PASSWORD.into())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    (a, b)
}
