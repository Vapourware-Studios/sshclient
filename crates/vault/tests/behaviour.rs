//! How the vault answers the renderer: validation, secrets kept on edit,
//! lock state, and the error messages the UI shows.

use serde_json::{Value, json};
use vault::{NewKey, Vault, VaultError};

const PASSWORD: &str = "correct horse battery";

fn unlocked() -> Vault {
    let mut vault = Vault::open_in_memory().unwrap();
    vault.setup(PASSWORD).unwrap();
    vault
}

fn message(err: VaultError) -> String {
    err.to_string()
}

fn demo_host() -> Value {
    json!({ "host": "example.com", "port": 22, "username": "demo", "password": "pw" })
}

#[test]
fn setup_rules_match_vault_js() {
    let mut vault = Vault::open_in_memory().unwrap();
    assert!(!vault.exists().unwrap());
    assert_eq!(
        message(vault.setup("short").unwrap_err()),
        "Master password must be at least 8 characters"
    );
    assert_eq!(
        message(vault.unlock(PASSWORD).unwrap_err()),
        "Vault not set up"
    );
    vault.setup(PASSWORD).unwrap();
    assert_eq!(
        message(vault.setup(PASSWORD).unwrap_err()),
        "Vault already exists"
    );
}

#[test]
fn locked_vault_refuses_records_but_not_known_hosts() {
    let mut vault = unlocked();
    vault.lock();
    assert!(!vault.is_unlocked());
    assert_eq!(message(vault.list_hosts().unwrap_err()), "Vault is locked");
    assert_eq!(
        message(vault.unlock("wrong password").unwrap_err()),
        "Incorrect password"
    );
    vault.trust_host_key("example.com", 22, "abc").unwrap();
    assert_eq!(
        vault.get_known_host_key("example.com", 22).unwrap(),
        Some("abc".into())
    );
}

#[test]
fn host_list_hides_secrets() {
    let vault = unlocked();
    let hosts = vault.save_host(&demo_host()).unwrap();
    let host = &hosts[0];
    assert_eq!(host["hasPassword"], json!(true));
    assert_eq!(host["hasPassphrase"], json!(false));
    assert!(host.get("password").is_none());
    assert_eq!(host["label"], json!(""));
    assert_eq!(host["color"], Value::Null);
}

#[test]
fn editing_a_host_with_a_blank_password_keeps_the_stored_one() {
    let vault = unlocked();
    let id = vault.save_host(&demo_host()).unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    vault
        .save_host(&json!({ "id": id, "label": "renamed", "password": "" }))
        .unwrap();
    let secret = vault.get_host_secret(&id).unwrap().unwrap();
    assert_eq!(secret["password"], json!("pw"));
    assert_eq!(secret["label"], json!("renamed"));
}

#[test]
fn host_validation_reports_every_problem() {
    let vault = unlocked();
    let err = vault
        .save_host(&json!({ "host": " ", "port": "99999" }))
        .unwrap_err();
    assert_eq!(
        message(err),
        "Host is required; Username is required; Port must be an integer between 1 and 65535; \
         A password, a private key, or a Keychain key is required"
    );
}

#[test]
fn host_validation_checks_key_file_and_flags() {
    let vault = unlocked();
    let err = vault
        .save_host(&json!({
            "host": "example.com", "port": 22, "username": "demo",
            "privateKeyPath": "/nonexistent/demo_key", "flags": "NoSuchFlag=1",
        }))
        .unwrap_err();
    let text = message(err);
    assert!(text.contains("Private key file does not exist"), "{text}");
    assert!(text.contains("NoSuchFlag"), "{text}");
}

#[test]
fn string_ports_are_stored_as_numbers() {
    let vault = unlocked();
    let hosts = vault
        .save_host(
            &json!({ "host": "example.com", "port": "2222", "username": "demo", "keyId": "k1" }),
        )
        .unwrap();
    assert_eq!(hosts[0]["port"], json!(2222));
}

#[test]
fn duplicate_and_delete_hosts() {
    let vault = unlocked();
    let id = vault.save_host(&demo_host()).unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let hosts = vault.duplicate_host(&id).unwrap();
    assert_eq!(hosts.len(), 2);
    assert_eq!(hosts[1]["label"], json!("example.com copy"));
    assert_eq!(
        message(vault.duplicate_host("missing").unwrap_err()),
        "Host not found"
    );
    assert_eq!(vault.delete_host(&id).unwrap().len(), 1);
}

#[test]
fn keys_hide_private_material_and_take_colors() {
    let vault = unlocked();
    let keys = vault
        .save_key(&NewKey {
            name: "demo".into(),
            key_type: "ed25519".into(),
            private: "PRIVATE".into(),
            public: "ssh-ed25519 AAAA demo".into(),
            fingerprint: "SHA256:x".into(),
            ..NewKey::default()
        })
        .unwrap();
    let id = keys[0]["id"].as_str().unwrap().to_owned();
    assert!(keys[0].get("private").is_none());
    assert_eq!(keys[0]["hasPassphrase"], json!(false));

    let keys = vault.set_key_color(&id, Some(&json!("#00ff00"))).unwrap();
    assert_eq!(keys[0]["color"], json!("#00ff00"));
    let keys = vault.set_key_color(&id, None).unwrap();
    assert_eq!(keys[0]["color"], Value::Null);
    assert_eq!(
        vault.get_key_secret(&id).unwrap().unwrap()["private"],
        json!("PRIVATE")
    );
    assert_eq!(
        message(vault.save_key(&NewKey::default()).unwrap_err()),
        "Key name and material are required"
    );
}

#[test]
fn snippets_validate_and_upsert() {
    let vault = unlocked();
    assert_eq!(
        message(
            vault
                .save_snippet(&json!({ "name": "x", "command": "  " }))
                .unwrap_err()
        ),
        "Snippet name and command are required"
    );
    let snippets = vault
        .save_snippet(
            &json!({ "id": "s1", "name": " up ", "command": "uptime", "targets": ["a", 2] }),
        )
        .unwrap();
    assert_eq!(snippets[0]["name"], json!("up"));
    assert_eq!(snippets[0]["targets"], json!(["a"]));
    assert!(snippets[0].get("runLocal").is_none());
    let snippets = vault
        .save_snippet(&json!({ "id": "s1", "name": "up", "command": "uptime -p" }))
        .unwrap();
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0]["command"], json!("uptime -p"));
}

#[test]
fn history_keeps_recordings_newest_first() {
    let vault = unlocked();
    vault
        .save_session_history(&json!({ "host": "a", "startedAt": 1000, "frames": [] }))
        .unwrap();
    let id = vault
        .save_session_history(&json!({ "host": "b", "startedAt": 2000, "frames": [] }))
        .unwrap();
    let history = vault.list_session_history().unwrap();
    assert_eq!(history[0]["host"], json!("b"));
    assert_eq!(history[0]["createdAt"], json!(2000));
    assert!(history[0].get("updatedAt").is_none());
    assert_eq!(vault.delete_session_history(&id).unwrap().len(), 1);
}

#[test]
fn password_change_keeps_every_record() {
    let mut vault = unlocked();
    vault.save_host(&demo_host()).unwrap();
    vault
        .meta_set_secret("token", Some(&json!({ "t": 1 })))
        .unwrap();
    assert_eq!(
        message(
            vault
                .change_password("wrong password", "new password 1")
                .unwrap_err()
        ),
        "Incorrect current password"
    );
    vault.change_password(PASSWORD, "new password 1").unwrap();
    vault.lock();
    assert!(vault.unlock(PASSWORD).is_err());
    vault.unlock("new password 1").unwrap();
    assert_eq!(vault.list_hosts().unwrap().len(), 1);
    assert_eq!(
        vault.meta_get_secret("token").unwrap(),
        Some(json!({ "t": 1 }))
    );
}

#[test]
fn known_hosts_keep_first_seen_on_change() {
    let vault = unlocked();
    vault.trust_host_key("Beta.example.com", 22, "old").unwrap();
    vault
        .trust_host_key("alpha.example.com", 2222, "a")
        .unwrap();
    let first_seen = vault.list_known_hosts().unwrap()[1].first_seen;
    vault.trust_host_key("Beta.example.com", 22, "new").unwrap();
    let list = vault.list_known_hosts().unwrap();
    assert_eq!(list[0].host, "alpha.example.com");
    assert_eq!(list[1].fingerprint, "new");
    assert_eq!(list[1].first_seen, first_seen);
    assert_eq!(
        vault
            .delete_known_host("alpha.example.com", 2222)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn sync_enumerate_lists_every_synced_record_with_timestamps() {
    let vault = unlocked();
    vault.save_host(&demo_host()).unwrap();
    vault
        .save_snippet(&json!({ "name": "up", "command": "uptime" }))
        .unwrap();
    vault
        .trust_host_key("example.com", 22, "SHA256:abc")
        .unwrap();
    vault
        .save_session_history(&json!({ "hostLabel": "demo", "data": "x" }))
        .unwrap();

    let items = vault.sync_enumerate().unwrap();
    let kinds: Vec<&str> = items.iter().map(|i| i.kind.as_str()).collect();
    assert_eq!(kinds, ["host", "snippet", "known_host"]);

    let host = &items[0].payload;
    assert_eq!(host["password"], "pw");
    assert!(host["createdAt"].is_i64() && host["updatedAt"].is_i64());

    let known = &items[2];
    assert_eq!(known.id, vault::known_host_sync_id("example.com", 22));
    assert_eq!(known.id.len(), 32);
    assert_eq!(known.payload["fingerprint"], "SHA256:abc");
}

#[test]
fn sync_apply_upserts_under_the_remote_id_and_delete_removes_it() {
    let vault = unlocked();
    let payload = json!({
        "host": "example.com", "port": 22, "username": "demo",
        "createdAt": 1000, "updatedAt": 2000
    });
    vault.sync_apply("host", "remote-1", &payload).unwrap();
    let items = vault.sync_enumerate().unwrap();
    assert_eq!(items[0].id, "remote-1");
    assert_eq!(items[0].payload, payload);

    vault
        .sync_apply(
            "known_host",
            "ignored",
            &json!({ "host": "example.com", "port": 22, "fingerprint": "fp", "firstSeen": 5 }),
        )
        .unwrap();
    assert_eq!(vault.list_known_hosts().unwrap()[0].first_seen, 5);

    vault.sync_delete_local("host", "remote-1").unwrap();
    let id = vault::known_host_sync_id("example.com", 22);
    vault.sync_delete_local("known_host", &id).unwrap();
    assert!(vault.sync_enumerate().unwrap().is_empty());

    assert_eq!(
        message(vault.sync_apply("bogus", "x", &json!({})).unwrap_err()),
        "Unknown sync record type: bogus"
    );
}

#[test]
fn sync_state_round_trips() {
    let vault = unlocked();
    vault.sync_state_set("host", "a", "h1", 3).unwrap();
    vault.sync_state_set("host", "a", "h2", 4).unwrap();
    vault.sync_state_set("key", "b", "h3", 5).unwrap();
    let state = vault.sync_state_all().unwrap();
    assert_eq!(state.len(), 2);
    assert!(
        state
            .iter()
            .any(|s| s.id == "a" && s.payload_hash == "h2" && s.server_version == 4)
    );
    vault.sync_state_delete("host", "a").unwrap();
    assert_eq!(vault.sync_state_all().unwrap().len(), 1);
    vault.sync_state_clear().unwrap();
    assert!(vault.sync_state_all().unwrap().is_empty());
}

#[test]
fn wrapped_values_open_with_a_key_derived_from_the_salt() {
    let vault = unlocked();
    let sealed = vault.wrap_with_vault_key(&json!({ "dek": "abc" })).unwrap();
    let salt = vault.salt_bytes().unwrap().unwrap();
    let key = vault::derive_key(PASSWORD, &salt).unwrap();
    assert_eq!(vault::unwrap_with_key(&key, &sealed).unwrap()["dek"], "abc");
    let other = vault::derive_key("wrong password!", &salt).unwrap();
    assert!(vault::unwrap_with_key(&other, &sealed).is_err());
}
