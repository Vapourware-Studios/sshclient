//! The Rust vault and the Electron build's vault.js must read each other's
//! files. These tests run the real vault.js under Node (skipped when Node
//! or its built-in SQLite is missing).

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use vault::Vault;

const PASSWORD: &str = "correct horse battery";
const NEW_PASSWORD: &str = "a different staple";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn node_available() -> bool {
    Command::new("node")
        .args(["-e", "require('node:sqlite')"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn run_node(dir: &Path, action: &str, password: &str) -> Value {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/node_vault.cjs");
    let vault_js = repo_root().join("src/main/vault.js");
    let out = Command::new("node")
        .arg("--no-warnings")
        .arg(script)
        .arg(vault_js)
        .arg(dir)
        .arg(action)
        .arg(password)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "node failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("node printed JSON")
}

fn rust_view(vault: &Vault) -> Value {
    let hosts = vault.list_hosts().unwrap();
    let host_secrets: Vec<Value> = hosts
        .iter()
        .map(|h| {
            Value::Object(
                vault
                    .get_host_secret(h["id"].as_str().unwrap())
                    .unwrap()
                    .unwrap(),
            )
        })
        .collect();
    let keys: Vec<Value> = vault
        .list_keys()
        .unwrap()
        .into_iter()
        .map(|mut k| {
            k.as_object_mut().unwrap().remove("createdAt");
            k
        })
        .collect();
    let key_secrets: Vec<Value> = keys
        .iter()
        .map(|k| {
            Value::Object(
                vault
                    .get_key_secret(k["id"].as_str().unwrap())
                    .unwrap()
                    .unwrap(),
            )
        })
        .collect();
    let snippets: Vec<Value> = vault
        .list_snippets()
        .unwrap()
        .into_iter()
        .map(|mut s| {
            let fields = s.as_object_mut().unwrap();
            fields.remove("createdAt");
            fields.remove("updatedAt");
            s
        })
        .collect();
    let known_hosts: Vec<Value> = vault
        .list_known_hosts()
        .unwrap()
        .into_iter()
        .map(|kh| json!({ "host": kh.host, "port": kh.port, "fingerprint": kh.fingerprint }))
        .collect();
    json!({
        "hosts": hosts,
        "hostSecrets": host_secrets,
        "keys": keys,
        "keySecrets": key_secrets,
        "snippets": snippets,
        "history": vault.list_session_history().unwrap(),
        "knownHosts": known_hosts,
        "meta": vault.meta_get_secret("sync_account").unwrap(),
    })
}

#[test]
fn rust_reads_a_vault_written_by_vault_js() {
    if !node_available() {
        eprintln!("skipping: node with node:sqlite not found");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let written = run_node(dir.path(), "write", PASSWORD);

    let mut vault = Vault::open(dir.path()).unwrap();
    assert!(vault.exists().unwrap());
    assert!(vault.unlock("wrong password").is_err());
    vault.unlock(PASSWORD).unwrap();

    assert_eq!(rust_view(&vault), written);
    assert_eq!(written["hosts"][0]["port"], json!(2222));
    assert_eq!(
        written["hostSecrets"][0]["password"],
        json!("demo-password")
    );
}

#[test]
fn vault_js_reads_a_vault_changed_by_rust() {
    if !node_available() {
        eprintln!("skipping: node with node:sqlite not found");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    run_node(dir.path(), "write", PASSWORD);

    {
        let mut vault = Vault::open(dir.path()).unwrap();
        vault.unlock(PASSWORD).unwrap();
        vault
            .save_host(&json!({
                "label": "second",
                "host": "192.0.2.10",
                "port": 22,
                "username": "demo",
                "password": "second-password",
            }))
            .unwrap();
        vault.change_password(PASSWORD, NEW_PASSWORD).unwrap();
        let expected = rust_view(&vault);

        let seen_by_node = run_node(dir.path(), "read", NEW_PASSWORD);
        assert_eq!(seen_by_node, expected);
        assert_eq!(seen_by_node["meta"], json!({ "token": "demo-token" }));
        assert_eq!(seen_by_node["hosts"].as_array().unwrap().len(), 2);
    }
}
