//! Turns one account's records into what the import dialog shows: keys,
//! connections with their resolved credentials, and snippets. Same fields
//! and wording as `buildPreview` in termiusImport.js.

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::records::{Id, TermiusRecord};
use crate::v8::Fields;

const DEFAULT_PORT: f64 = 22.0;
const SHARED_REASON: &str =
    "Shared via a Termius Team — its credentials live on Termius's servers, not on this device";
const NO_USERNAME_REASON: &str = "No username saved for this host in Termius";
const NO_SECRET_REASON: &str =
    "No password or key saved for this host in Termius (prompt-at-connect)";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewKey {
    pub local_id: String,
    pub name: String,
    pub private: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewConnection {
    pub local_id: String,
    pub termius_host_id: Id,
    pub name: String,
    pub host: String,
    pub port: Value,
    pub username: String,
    pub auth_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_local_id: Option<String>,
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_reason: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSnippet {
    pub local_id: String,
    pub name: String,
    pub command: String,
    pub termius_host_ids: Vec<Id>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Preview {
    pub keys: Vec<PreviewKey>,
    pub connections: Vec<PreviewConnection>,
    pub snippets: Vec<PreviewSnippet>,
}

#[derive(Default)]
struct Index<'a> {
    hosts: IndexMap<Id, &'a TermiusRecord>,
    ssh_configs: IndexMap<Id, &'a TermiusRecord>,
    settings: IndexMap<Id, &'a TermiusRecord>,
    identities: IndexMap<Id, &'a TermiusRecord>,
    keys: IndexMap<Id, &'a TermiusRecord>,
    config_identities: Vec<&'a TermiusRecord>,
    snippets: IndexMap<Id, &'a TermiusRecord>,
    host_snippets: Vec<&'a TermiusRecord>,
}

fn index_records(records: &[TermiusRecord]) -> Index<'_> {
    let mut idx = Index::default();
    for r in records {
        let map = match r.db_name.as_str() {
            "hosts" => &mut idx.hosts,
            "ssh_configs" => &mut idx.ssh_configs,
            "settings" => &mut idx.settings,
            "ssh_identities" => &mut idx.identities,
            "keys" => &mut idx.keys,
            "snippets" => &mut idx.snippets,
            "ssh_config_identities" => {
                idx.config_identities.push(r);
                continue;
            }
            "host_snippets" => {
                idx.host_snippets.push(r);
                continue;
            }
            _ => continue,
        };
        map.insert(r.termius_id, r);
    }
    idx
}

/// A non-empty string field.
fn str_field(fields: &Fields, name: &str) -> Option<String> {
    match fields.get(name) {
        Some(Some(Value::String(s))) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn truthy(fields: &Fields, name: &str) -> bool {
    match fields.get(name) {
        Some(Some(Value::Bool(b))) => *b,
        Some(Some(Value::Number(n))) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Some(Value::String(s))) => !s.is_empty(),
        Some(Some(Value::Array(_) | Value::Object(_))) => true,
        _ => false,
    }
}

fn label_or(fields: &Fields, fallback: impl FnOnce() -> String) -> String {
    str_field(fields, "label").unwrap_or_else(fallback)
}

fn build_keys(idx: &Index) -> (Vec<PreviewKey>, IndexMap<Id, String>) {
    let mut keys = Vec::new();
    let mut local_ids = IndexMap::new();
    for k in idx.keys.values() {
        let Some(private) = str_field(&k.decrypted, "private_key") else {
            continue;
        };
        let local_id = format!("tk{}", keys.len());
        local_ids.insert(k.termius_id, local_id.clone());
        keys.push(PreviewKey {
            local_id,
            name: label_or(&k.decrypted, || {
                format!("Termius key {}", js_num(k.termius_id))
            }),
            private,
            public: str_field(&k.decrypted, "public_key"),
            passphrase: str_field(&k.decrypted, "passphrase"),
        });
    }
    (keys, local_ids)
}

fn build_snippets(idx: &Index) -> Vec<PreviewSnippet> {
    let mut snippets = Vec::new();
    for s in idx.snippets.values() {
        let Some(command) = str_field(&s.decrypted, "script") else {
            continue;
        };
        let termius_host_ids = idx
            .host_snippets
            .iter()
            .filter(|hs| hs.foreign_keys.get("snippet") == Some(&s.termius_id))
            .filter_map(|hs| hs.foreign_keys.get("host").copied())
            .collect();
        snippets.push(PreviewSnippet {
            local_id: format!("ts{}", snippets.len()),
            name: label_or(&s.decrypted, || {
                format!("Termius snippet {}", js_num(s.termius_id))
            }),
            command,
            termius_host_ids,
        });
    }
    snippets
}

fn identity_by_ssh_config<'a>(idx: &Index<'a>) -> IndexMap<Id, &'a TermiusRecord> {
    let mut map = IndexMap::new();
    for rel in &idx.config_identities {
        let (Some(config_id), Some(identity_id)) = (
            rel.foreign_keys.get("ssh_config"),
            rel.foreign_keys.get("identity"),
        ) else {
            continue;
        };
        if let Some(identity) = idx.identities.get(identity_id) {
            map.insert(*config_id, *identity);
        }
    }
    map
}

/// What one host's identity resolves to.
#[derive(Default)]
struct Credentials {
    username: String,
    password: Option<String>,
    private_key: Option<String>,
    passphrase: Option<String>,
    key_local_id: Option<String>,
}

impl Credentials {
    fn auth_type(&self) -> &'static str {
        if self.private_key.is_some() {
            "key"
        } else {
            "password"
        }
    }
}

fn resolve_credentials(
    identity: &TermiusRecord,
    idx: &Index,
    key_ids: &IndexMap<Id, String>,
) -> Credentials {
    let id_body = &identity.decrypted;
    let linked = identity
        .foreign_keys
        .get("ssh_key")
        .and_then(|k| idx.keys.get(k));
    let from_key = |name: &str| linked.and_then(|k| str_field(&k.decrypted, name));
    let mut creds = Credentials {
        username: str_field(id_body, "username")
            .or_else(|| from_key("username"))
            .unwrap_or_default(),
        ..Credentials::default()
    };
    if let Some(private_key) = from_key("private_key") {
        creds.private_key = Some(private_key);
        creds.passphrase = from_key("passphrase");
        creds.key_local_id = linked.and_then(|k| key_ids.get(&k.termius_id).cloned());
    } else {
        creds.password = str_field(id_body, "password").or_else(|| from_key("password"));
    }
    creds
}

fn invalid_reason(host: &TermiusRecord, creds: &Credentials) -> &'static str {
    if truthy(&host.decrypted, "is_shared") {
        SHARED_REASON
    } else if creds.username.is_empty() {
        NO_USERNAME_REASON
    } else {
        NO_SECRET_REASON
    }
}

fn build_connection(
    local_id: String,
    host: &TermiusRecord,
    idx: &Index,
    key_ids: &IndexMap<Id, String>,
    identities: &IndexMap<Id, &TermiusRecord>,
) -> PreviewConnection {
    let config_id = host.foreign_keys.get("ssh_config");
    let settings = config_id
        .and_then(|id| idx.settings.get(id).or_else(|| idx.ssh_configs.get(id)))
        .map(|r| &r.decrypted);
    let port = match settings.and_then(|s| s.get("port")) {
        Some(Some(Value::Number(n))) => Value::Number(n.clone()),
        _ => crate::v8::number(DEFAULT_PORT),
    };
    let address = str_field(&host.decrypted, "address").unwrap_or_default();
    let creds = config_id
        .and_then(|id| identities.get(id))
        .map(|identity| resolve_credentials(identity, idx, key_ids))
        .unwrap_or_default();
    let valid = !address.is_empty()
        && !creds.username.is_empty()
        && (creds.password.is_some()
            || creds.private_key.is_some()
            || creds.key_local_id.is_some());
    PreviewConnection {
        local_id,
        termius_host_id: host.termius_id,
        name: str_field(&host.decrypted, "label").unwrap_or_else(|| address.clone()),
        host: address,
        port,
        username: creds.username.clone(),
        auth_type: creds.auth_type(),
        invalid_reason: (!valid).then(|| invalid_reason(host, &creds)),
        password: creds.password,
        private_key: creds.private_key,
        passphrase: creds.passphrase,
        key_local_id: creds.key_local_id,
        valid,
    }
}

pub fn build_preview(records: &[TermiusRecord]) -> Preview {
    let idx = index_records(records);
    let (keys, key_ids) = build_keys(&idx);
    let identities = identity_by_ssh_config(&idx);
    let connections = idx
        .hosts
        .values()
        .enumerate()
        .map(|(i, host)| build_connection(format!("tc{i}"), host, &idx, &key_ids, &identities))
        .collect();
    Preview {
        keys,
        connections,
        snippets: build_snippets(&idx),
    }
}

/// A number the way a JS template literal prints it.
fn js_num(id: Id) -> String {
    crate::v8::number(id.0).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(db: &str, id: f64, decrypted: Value, fks: &[(&str, f64)]) -> TermiusRecord {
        let decrypted = decrypted
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), Some(v.clone())))
            .collect();
        TermiusRecord {
            db_name: db.into(),
            termius_id: Id(id),
            foreign_keys: fks.iter().map(|(k, v)| ((*k).to_owned(), Id(*v))).collect(),
            decrypted,
        }
    }

    #[test]
    fn password_auth_resolves_through_ssh_config_identities() {
        let records = [
            record(
                "hosts",
                1.0,
                json!({ "address": "example.com", "label": "Example" }),
                &[("ssh_config", 10.0)],
            ),
            record("settings", 10.0, json!({ "port": 2222 }), &[]),
            record(
                "ssh_identities",
                20.0,
                json!({ "username": "root", "password": "hunter2", "is_visible": true }),
                &[],
            ),
            record(
                "ssh_config_identities",
                30.0,
                json!({}),
                &[("ssh_config", 10.0), ("identity", 20.0)],
            ),
        ];
        let preview = build_preview(&records);
        assert!(preview.keys.is_empty());
        let conn = serde_json::to_value(&preview.connections[0]).unwrap();
        assert_eq!(
            conn,
            json!({
                "localId": "tc0", "termiusHostId": 1, "name": "Example", "host": "example.com",
                "port": 2222, "username": "root", "authType": "password", "password": "hunter2",
                "valid": true
            })
        );
    }

    #[test]
    fn key_auth_links_the_imported_key() {
        let records = [
            record(
                "hosts",
                1.0,
                json!({ "address": "example.com", "label": "Example" }),
                &[("ssh_config", 10.0)],
            ),
            record("settings", 10.0, json!({ "port": 22 }), &[]),
            record(
                "keys",
                40.0,
                json!({ "label": "my key", "private_key": "PRIVATE", "public_key": "PUBLIC", "username": "deploy" }),
                &[],
            ),
            record(
                "ssh_identities",
                20.0,
                json!({ "is_visible": false }),
                &[("ssh_key", 40.0)],
            ),
            record(
                "ssh_config_identities",
                30.0,
                json!({}),
                &[("ssh_config", 10.0), ("identity", 20.0)],
            ),
        ];
        let preview = build_preview(&records);
        assert_eq!(preview.keys.len(), 1);
        assert_eq!(preview.keys[0].private, "PRIVATE");
        let conn = &preview.connections[0];
        assert_eq!(conn.auth_type, "key");
        assert_eq!(conn.username, "deploy");
        assert_eq!(conn.key_local_id.as_deref(), Some("tk0"));
        assert!(conn.valid);
    }

    #[test]
    fn hosts_without_credentials_are_invalid_with_a_reason() {
        let records = [
            record(
                "hosts",
                1.0,
                json!({ "address": "example.com", "label": "Example" }),
                &[],
            ),
            record(
                "hosts",
                2.0,
                json!({ "address": "192.0.2.7", "is_shared": true }),
                &[],
            ),
        ];
        let preview = build_preview(&records);
        assert!(!preview.connections[0].valid);
        assert_eq!(
            preview.connections[0].invalid_reason,
            Some(NO_USERNAME_REASON)
        );
        assert_eq!(preview.connections[0].port, json!(22));
        assert_eq!(preview.connections[1].name, "192.0.2.7");
        assert_eq!(preview.connections[1].invalid_reason, Some(SHARED_REASON));
    }

    #[test]
    fn snippets_carry_their_command_and_target_hosts() {
        let records = [
            record(
                "snippets",
                100.0,
                json!({ "label": "Restart nginx", "script": "sudo systemctl restart nginx" }),
                &[],
            ),
            record("snippets", 101.0, json!({ "label": "Empty" }), &[]),
            record("hosts", 1.0, json!({ "address": "a.example.com" }), &[]),
            record("hosts", 2.0, json!({ "address": "b.example.com" }), &[]),
            record(
                "host_snippets",
                200.0,
                json!({}),
                &[("host", 1.0), ("snippet", 100.0)],
            ),
            record(
                "host_snippets",
                201.0,
                json!({}),
                &[("host", 2.0), ("snippet", 100.0)],
            ),
        ];
        let snippets = build_preview(&records).snippets;
        assert_eq!(snippets.len(), 1);
        assert_eq!(snippets[0].name, "Restart nginx");
        assert_eq!(snippets[0].command, "sudo systemctl restart nginx");
        assert_eq!(snippets[0].termius_host_ids, [Id(1.0), Id(2.0)]);
    }

    #[test]
    fn unnamed_keys_and_snippets_get_a_numbered_name() {
        let records = [
            record("keys", 7.0, json!({ "private_key": "PRIVATE" }), &[]),
            record("snippets", 8.0, json!({ "script": "uptime" }), &[]),
        ];
        let preview = build_preview(&records);
        assert_eq!(preview.keys[0].name, "Termius key 7");
        assert_eq!(preview.snippets[0].name, "Termius snippet 8");
    }
}
