//! The Rust port must extract exactly what termiusImport.js does. Builds a
//! synthetic Termius store (a LevelDB log of V8-serialized records with
//! sealed fields), runs the real JS over it under Node and compares.
//! Skipped when Node is missing.

use std::path::Path;
use std::process::Command;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use crypto_secretbox::aead::{Aead, KeyInit};
use crypto_secretbox::{Key, Nonce, XSalsa20Poly1305};
use serde_json::{Value, json};
use termius::extract::read_entries_from;
use termius::preview::build_preview;
use termius::records::{build_db_name_map, collect_records, decrypted_field_count, record_signals};

const KEY: [u8; 32] = [11; 32];
const OTHER_KEY: [u8; 32] = [12; 32];

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A V8-serialized object, written field by field.
#[derive(Default)]
struct Obj(Vec<u8>, u64);

impl Obj {
    fn key(mut self, k: &str) -> Self {
        self.0.push(0x22);
        varint(k.len() as u64, &mut self.0);
        self.0.extend_from_slice(k.as_bytes());
        self.1 += 1;
        self
    }
    fn str(self, k: &str, v: &str) -> Self {
        let mut s = self.key(k);
        s.0.push(0x22);
        varint(v.len() as u64, &mut s.0);
        s.0.extend_from_slice(v.as_bytes());
        s
    }
    fn utf8(self, k: &str, v: &str) -> Self {
        let mut s = self.key(k);
        s.0.push(0x53);
        varint(v.len() as u64, &mut s.0);
        s.0.extend_from_slice(v.as_bytes());
        s
    }
    fn int(self, k: &str, v: i64) -> Self {
        let mut s = self.key(k);
        s.0.push(0x49);
        varint(((v << 1) ^ (v >> 63)) as u64, &mut s.0);
        s
    }
    fn double(self, k: &str, v: f64) -> Self {
        let mut s = self.key(k);
        s.0.push(0x4e);
        s.0.extend_from_slice(&v.to_le_bytes());
        s
    }
    fn bool(self, k: &str, v: bool) -> Self {
        let mut s = self.key(k);
        s.0.push(if v { 0x54 } else { 0x46 });
        s
    }
    fn fk(self, k: &str, id: i64) -> Self {
        let mut s = self.key(k);
        s.0.push(0x6f);
        s.0.extend(Obj::default().int("id", id).close());
        s
    }
    fn sealed(self, k: &str, plain: &str) -> Self {
        self.sealed_with(&KEY, k, plain)
    }
    fn sealed_with(self, key: &[u8; 32], k: &str, plain: &str) -> Self {
        let nonce = [self.1 as u8; 24];
        let cipher = XSalsa20Poly1305::new(Key::from_slice(key));
        let mut blob = vec![0x04, 0x00];
        blob.extend_from_slice(&nonce);
        blob.extend(
            cipher
                .encrypt(Nonce::from_slice(&nonce), plain.as_bytes())
                .unwrap(),
        );
        self.str(k, &B64.encode(blob))
    }
    fn close(mut self) -> Vec<u8> {
        self.0.push(0x7b);
        varint(self.1, &mut self.0);
        self.0
    }
}

fn record(db: u8, id: i64, fields: Obj) -> (Vec<u8>, Vec<u8>) {
    let mut key = vec![0, db, 1, 1];
    key.extend_from_slice(&(id as u32).to_be_bytes());
    let mut value = vec![0xff, 0x0f, 0x6f];
    value.extend(fields.int("id", id).str("status", "SYNCHRONIZED").close());
    (key, value)
}

fn name_row(db: u8, name: &str) -> (Vec<u8>, Vec<u8>) {
    let value = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
    (vec![0, db, 0, 0, 0x32, 1, 0], value)
}

fn fixture_rows() -> Vec<(Vec<u8>, Vec<u8>)> {
    let names = [
        "hosts",
        "settings",
        "ssh_identities",
        "ssh_config_identities",
        "keys",
        "snippets",
        "host_snippets",
        "ssh_configs",
    ];
    let mut rows: Vec<_> = names
        .iter()
        .zip(1u8..)
        .map(|(n, db)| name_row(db, n))
        .collect();
    let o = Obj::default;
    rows.extend([
        record(
            1,
            101,
            o().sealed("address", "example.com")
                .sealed("label", "Web")
                .fk("ssh_config", 201)
                .str("updated_at", "2026-06-01T08:00:00"),
        ),
        record(
            1,
            102,
            o().sealed("address", "192.0.2.10")
                .sealed("content", r#"{"label":"Db ü","is_shared":false}"#)
                .fk("ssh_config", 202)
                .str("updated_at", "2026-05-25T10:07:45Z"),
        ),
        record(
            1,
            103,
            o().sealed("address", "demo")
                .bool("is_shared", true)
                .str("updated_at", "2026-05-25T10:07:45.123+02:00"),
        ),
        record(
            1,
            105,
            o().sealed_with(&OTHER_KEY, "label", "hidden")
                .sealed("address", "192.0.2.11")
                .utf8("note", "héllo ✓"),
        ),
        record(2, 201, o().int("port", 2222)),
        record(2, 202, o().double("port", 2200.0)),
        record(
            3,
            301,
            o().sealed("username", "demo").sealed("password", "hunter2"),
        ),
        record(3, 302, o().sealed("username", "deploy").fk("ssh_key", 501)),
        record(4, 401, o().fk("ssh_config", 201).fk("identity", 301)),
        record(4, 402, o().fk("ssh_config", 202).fk("identity", 302)),
        record(
            5,
            501,
            o().sealed("label", "deploy key")
                .sealed("private_key", "demo-key-material\nline two")
                .sealed("public_key", "ssh-ed25519 AAAA demo@example.com")
                .sealed("passphrase", "pw"),
        ),
        record(5, 502, o().sealed("private_key", "PRIVATE2")),
        record(
            6,
            601,
            o().sealed("label", "Uptime").sealed("script", "uptime"),
        ),
        record(6, 602, o().sealed("label", "Nothing")),
        record(7, 701, o().fk("host", 101).fk("snippet", 601)),
        record(7, 702, o().fk("host", 102).fk("snippet", 601)),
    ]);
    let mut deleted = record(1, 104, o().sealed("address", "192.0.2.12"));
    deleted.1 = [
        vec![0xff, 0x0f, 0x6f],
        o().int("id", 104).str("status", "deleted").close(),
    ]
    .concat();
    rows.push(deleted);
    rows.push((vec![0, 1, 1, 2, 9], vec![0x6f, 0x7b, 0]));
    rows.sort();
    rows
}

/// One LevelDB log file holding every row in one write batch.
fn write_log(dir: &Path, rows: &[(Vec<u8>, Vec<u8>)]) {
    let mut batch = 1u64.to_le_bytes().to_vec();
    batch.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (k, v) in rows {
        batch.push(1);
        varint(k.len() as u64, &mut batch);
        batch.extend_from_slice(k);
        varint(v.len() as u64, &mut batch);
        batch.extend_from_slice(v);
    }
    assert!(batch.len() < 32_000, "fixture must fit one log block");
    let mut file = vec![0; 4];
    file.extend_from_slice(&(batch.len() as u16).to_le_bytes());
    file.push(1);
    file.extend(batch);
    std::fs::write(dir.join("000003.log"), file).unwrap();
    std::fs::write(dir.join("LOCK"), b"").unwrap();
}

fn number(n: f64) -> Value {
    termius::v8::number(n)
}

#[test]
fn extraction_matches_termius_import_js() {
    if !node_available() {
        eprintln!("node not found; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write_log(dir.path(), &fixture_rows());

    let entries = read_entries_from(dir.path()).unwrap();
    let records = collect_records(&entries, &build_db_name_map(&entries), &KEY);
    let signals = record_signals(&entries);
    let rust = json!({
        "score": decrypted_field_count(&records),
        "signals": { "recordTime": number(signals.record_time), "highestId": number(signals.highest_id) },
        "preview": build_preview(&records),
    });

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new("node")
        .arg(manifest.join("tests/fixtures/node_termius.cjs"))
        .arg(manifest.join("../../src/main/termiusImport.js"))
        .arg(dir.path())
        .arg(B64.encode(KEY))
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let js: Value = serde_json::from_slice(&out.stdout).expect("node printed JSON");

    assert_eq!(rust, js);
    assert_eq!(rust["preview"]["connections"].as_array().unwrap().len(), 4);
    assert_eq!(rust["preview"]["keys"].as_array().unwrap().len(), 2);
}
