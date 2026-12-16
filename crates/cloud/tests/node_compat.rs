//! Payload hashes and record ciphertext must match the Electron build's
//! sync.js exactly, or two devices would never agree on what changed.
//! Runs the real sync.js under Node; skipped when Node is missing.

use std::path::Path;
use std::process::Command;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use cloud::canonical::{canonical, hash_payload};
use cloud::record::{Ciphertext, decode_dek, decrypt_record, encrypt_record};
use serde_json::{Value, json};

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn node(action: &str, args: Value) -> Value {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new("node")
        .arg(dir.join("tests/fixtures/node_sync.cjs"))
        .arg(dir.join("../../src/main/sync.js"))
        .arg(action)
        .arg(args.to_string())
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("node printed JSON")
}

fn tricky_payload() -> Value {
    json!({
        "zeta": "last",
        "host": "example.com",
        "port": 22,
        "nested": { "b": [1, 2.5, -0.000001, 1e21, 1.5e-7, null], "a": true },
        "text": "quote\" back\\ nl\n tab\t ctl\u{1} é 😀 \u{2028}",
        "\u{FF5E}": 1,
        "\u{1F600}": 2,
        "empty": {},
        "list": [],
        "createdAt": 1_700_000_000_000_i64
    })
}

const DEK: [u8; 32] = [9; 32];

#[test]
fn canonical_form_and_hash_match_sync_js() {
    if !node_available() {
        eprintln!("node not found; skipping");
        return;
    }
    let payload = tricky_payload();
    let js = node("hash", json!({ "payload": payload }));
    assert_eq!(js["canonical"], canonical(&payload));
    assert_eq!(js["hash"], hash_payload(&payload));
}

#[test]
fn records_cross_between_sync_js_and_rust() {
    if !node_available() {
        eprintln!("node not found; skipping");
        return;
    }
    let dek_b64 = B64.encode(DEK);
    let dek = decode_dek(&dek_b64).unwrap();
    let payload = tricky_payload();

    let from_js = node(
        "encrypt",
        json!({ "dek": dek_b64, "type": "host", "id": "h1", "payload": payload }),
    );
    let sealed: Ciphertext = serde_json::from_value(from_js).unwrap();
    assert_eq!(
        decrypt_record(&dek, "host", "h1", &sealed).unwrap(),
        payload
    );

    let (sealed, _) = encrypt_record(&dek, "host", "h1", &payload).unwrap();
    let mut record = serde_json::to_value(&sealed).unwrap();
    record["type"] = json!("host");
    record["id"] = json!("h1");
    let back = node("decrypt", json!({ "dek": dek_b64, "record": record }));
    assert_eq!(back, payload);
}
