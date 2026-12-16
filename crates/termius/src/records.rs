//! Termius records out of IndexedDB rows: the row keys, the database names,
//! the XSalsa20-Poly1305 fields, and the age signals read in the clear.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use crypto_secretbox::aead::{Aead, KeyInit};
use crypto_secretbox::{Key, Nonce, XSalsa20Poly1305};
use indexmap::IndexMap;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::b64;
use crate::v8::{self, Fields};

/// One `(key, value)` row of the LevelDB store.
pub type Entry = (Vec<u8>, Vec<u8>);

const VERSION_TAG: u8 = 0x04;
const NONCE_LEN: usize = 24;
const HEADER_LEN: usize = 2 + NONCE_LEN;
const MIN_BLOB_LEN: usize = HEADER_LEN + 16;
const MIN_ENCRYPTED_LEN: usize = 32;
const RECORD_STORE: u8 = 0x01;
const PRIMARY_INDEX: u8 = 0x01;

/// A JS number used as a record id: equal and hashed by value.
#[derive(Debug, Clone, Copy)]
pub struct Id(pub f64);

impl PartialEq for Id {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for Id {}

impl Hash for Id {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // `+ 0.0` folds -0 into 0, which JS Maps also treat as one key.
        (self.0 + 0.0).to_bits().hash(state);
    }
}

impl Serialize for Id {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        v8::number(self.0).serialize(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdbKey {
    pub db_id: u8,
    pub object_store_id: u8,
    pub index_id: u8,
}

pub fn decode_idb_key(key: &[u8]) -> Option<IdbKey> {
    if key.len() < 4 || key[0] != 0x00 {
        return None;
    }
    Some(IdbKey {
        db_id: key[1],
        object_store_id: key[2],
        index_id: key[3],
    })
}

fn is_record_row(key: &[u8]) -> bool {
    decode_idb_key(key)
        .is_some_and(|k| k.index_id == PRIMARY_INDEX && k.object_store_id == RECORD_STORE)
}

/// IndexedDB database id → name, from the metadata rows that name them
/// (UTF-16BE values).
pub fn build_db_name_map(entries: &[Entry]) -> HashMap<u8, String> {
    let mut map = HashMap::new();
    for (k, v) in entries {
        let is_name_row =
            k.len() >= 7 && k[0] == 0 && k[2] == 0 && k[3] == 0 && k[4..7] == [0x32, 0x01, 0x00];
        if !is_name_row || v.is_empty() || v.len() % 2 != 0 {
            continue;
        }
        let units: Vec<u16> = v
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_be_bytes([p[0], p[1]]))
            .collect();
        map.insert(k[1], String::from_utf16_lossy(&units));
    }
    map
}

fn looks_encrypted(s: &str) -> bool {
    s.len() >= MIN_ENCRYPTED_LEN
        && s.starts_with("BA")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
}

/// Opens one sealed field, or `None` when it is not one or the key is wrong.
pub fn decrypt_blob(master_key: &[u8; 32], blob_b64: &str) -> Option<String> {
    let data = b64::decode_lenient(blob_b64);
    if data.len() < MIN_BLOB_LEN || data[0] != VERSION_TAG {
        return None;
    }
    let cipher = XSalsa20Poly1305::new(Key::from_slice(master_key));
    let plain = cipher
        .decrypt(Nonce::from_slice(&data[2..HEADER_LEN]), &data[HEADER_LEN..])
        .ok()?;
    let text = String::from_utf8_lossy(&plain);
    Some(text.trim_end_matches('\0').to_owned())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Extracted {
    pub termius_id: Id,
    pub status: Option<String>,
    pub foreign_keys: IndexMap<String, Id>,
    pub body: Fields,
}

fn id_from_object(value: &Value) -> Option<Id> {
    value.as_object()?.get("id")?.as_f64().map(Id)
}

/// Splits an envelope into foreign keys and body, opening what is sealed.
pub fn extract_record(envelope: &Fields, master_key: &[u8; 32]) -> Option<Extracted> {
    let termius_id = Id(envelope.get("id")?.as_ref()?.as_f64()?);
    let mut foreign_keys = IndexMap::new();
    let mut body = Fields::new();
    for (key, value) in envelope {
        if matches!(key.as_str(), "id" | "local_id" | "updated_at" | "status") {
            continue;
        }
        if let Some(fk) = value.as_ref().and_then(id_from_object) {
            foreign_keys.insert(key.clone(), fk);
            continue;
        }
        match value {
            Some(Value::String(s)) if looks_encrypted(s) => {
                if let Some(plain) = decrypt_blob(master_key, s) {
                    add_decrypted(&mut body, key, plain);
                }
            }
            _ => {
                body.insert(key.clone(), value.clone());
            }
        }
    }
    let status = match envelope.get("status") {
        Some(Some(Value::String(s))) => Some(s.clone()),
        _ => None,
    };
    Some(Extracted {
        termius_id,
        status,
        foreign_keys,
        body,
    })
}

/// A sealed `content` field holds a JSON object of further fields; those
/// fill in what the envelope did not already say.
fn add_decrypted(body: &mut Fields, key: &str, plain: String) {
    if key == "content"
        && let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(&plain)
    {
        for (k, v) in parsed {
            body.entry(k).or_insert(Some(v));
        }
        return;
    }
    body.insert(key.to_owned(), Some(Value::String(plain)));
}

fn is_inactive_status(status: Option<&str>) -> bool {
    let Some(status) = status.filter(|s| !s.is_empty()) else {
        return false;
    };
    let s = status.to_lowercase();
    matches!(s.as_str(), "deleted" | "removed" | "delete") || s.ends_with("_failed")
}

#[derive(Debug, Clone, PartialEq)]
pub struct TermiusRecord {
    pub db_name: String,
    pub termius_id: Id,
    pub foreign_keys: IndexMap<String, Id>,
    pub decrypted: Fields,
}

/// Every live record the key can be applied to. A record survives the
/// wrong key (its id and status are in the clear); only its sealed fields
/// go missing.
pub fn collect_records(
    entries: &[Entry],
    db_names: &HashMap<u8, String>,
    master_key: &[u8; 32],
) -> Vec<TermiusRecord> {
    let mut found = Vec::new();
    for (k, v) in entries {
        let Some(idb) = decode_idb_key(k).filter(|_| is_record_row(k)) else {
            continue;
        };
        let Some(db_name) = db_names.get(&idb.db_id).filter(|n| !n.is_empty()) else {
            continue;
        };
        let Some(rec) = v8::decode_envelope(v).and_then(|e| extract_record(&e, master_key)) else {
            continue;
        };
        if is_inactive_status(rec.status.as_deref()) {
            continue;
        }
        found.push(TermiusRecord {
            db_name: db_name.clone(),
            termius_id: rec.termius_id,
            foreign_keys: rec.foreign_keys,
            decrypted: rec.body,
        });
    }
    found
}

/// How much a key opened: every body field counts, and only the sealed
/// ones depend on the key.
pub fn decrypted_field_count(records: &[TermiusRecord]) -> usize {
    records.iter().map(|r| r.decrypted.len()).sum()
}

/// What the records say about how current a database is, read without a
/// key: the newest `updated_at` and the highest id.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Signals {
    pub record_time: f64,
    pub highest_id: f64,
}

pub fn record_signals(entries: &[Entry]) -> Signals {
    let mut out = Signals::default();
    for (k, v) in entries {
        if !is_record_row(k) {
            continue;
        }
        let Some(envelope) = v8::decode_envelope(v) else {
            continue;
        };
        let t = parse_record_time(envelope.get("updated_at").and_then(Option::as_ref));
        if t > out.record_time {
            out.record_time = t;
        }
        if let Some(id) = envelope
            .get("id")
            .and_then(Option::as_ref)
            .and_then(Value::as_f64)
            && id > out.highest_id
        {
            out.highest_id = id;
        }
    }
    out
}

fn parse_record_time(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => crate::time::parse_ms(s).unwrap_or(0.0),
        _ => 0.0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::v8::tests::*;
    use serde_json::json;

    pub fn seal(key: &[u8; 32], nonce: [u8; 24], plaintext: &str) -> String {
        let cipher = XSalsa20Poly1305::new(Key::from_slice(key));
        let sealed = cipher
            .encrypt(Nonce::from_slice(&nonce), plaintext.as_bytes())
            .unwrap();
        let mut blob = vec![VERSION_TAG, 0x00];
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&sealed);
        b64::encode(&blob)
    }

    pub fn idb_key(db_id: u8) -> Vec<u8> {
        vec![0x00, db_id, RECORD_STORE, PRIMARY_INDEX]
    }

    pub fn stamped(id: i64, updated_at: Option<&str>, status: &str) -> Entry {
        let mut bytes = vec![0x6f];
        push_key_int("id", id, &mut bytes);
        push_key_str("status", status, &mut bytes);
        if let Some(t) = updated_at {
            push_key_str("updated_at", t, &mut bytes);
        }
        close_obj(3, &mut bytes);
        (idb_key(1), bytes)
    }

    #[test]
    fn extract_record_separates_foreign_keys_from_plaintext() {
        let mut bytes = vec![0x6f];
        push_key_int("id", 45_716_684, &mut bytes);
        push_key_str("updated_at", "2026-05-25T10:07:45", &mut bytes);
        push_key_str("status", "SYNCHRONIZED", &mut bytes);
        push_key_obj_id("ssh_config", 45_672_876, &mut bytes);
        push_str("group", &mut bytes);
        bytes.push(0x30);
        push_key_str("backspace", "default", &mut bytes);
        push_key_int("local_id", 16, &mut bytes);
        close_obj(7, &mut bytes);

        let envelope = v8::decode_envelope(&bytes).unwrap();
        let rec = extract_record(&envelope, &[0; 32]).unwrap();
        assert_eq!(rec.termius_id, Id(45_716_684.0));
        assert_eq!(rec.status.as_deref(), Some("SYNCHRONIZED"));
        assert_eq!(rec.foreign_keys["ssh_config"], Id(45_672_876.0));
        assert_eq!(rec.body["backspace"], Some(json!("default")));
        assert_eq!(rec.body["group"], Some(Value::Null));
        assert_eq!(rec.body.len(), 2);
    }

    #[test]
    fn decrypt_blob_round_trips_and_rejects_bad_versions() {
        let key = [7u8; 32];
        let blob = seal(&key, [3; 24], "super secret password");
        assert_eq!(
            decrypt_blob(&key, &blob).as_deref(),
            Some("super secret password")
        );
        assert_eq!(decrypt_blob(&[8; 32], &blob), None);
        let mut bogus = vec![0x01, 0x00];
        bogus.extend_from_slice(&[0; 40]);
        assert_eq!(decrypt_blob(&key, &b64::encode(&bogus)), None);
    }

    #[test]
    fn sealed_content_fills_in_missing_fields_only() {
        let key = [5u8; 32];
        let mut bytes = vec![0x6f];
        push_key_int("id", 9, &mut bytes);
        push_key_str("label", "outer", &mut bytes);
        let content = seal(&key, [1; 24], r#"{"label":"inner","address":"demo"}"#);
        push_key_str("content", &content, &mut bytes);
        close_obj(3, &mut bytes);

        let envelope = v8::decode_envelope(&bytes).unwrap();
        let rec = extract_record(&envelope, &key).unwrap();
        assert_eq!(rec.body["label"], Some(json!("outer")));
        assert_eq!(rec.body["address"], Some(json!("demo")));
        assert!(!rec.body.contains_key("content"));
    }

    #[test]
    fn a_stale_key_of_the_right_length_opens_nothing() {
        let live = [1u8; 32];
        let stale = [2u8; 32];
        let mut bytes = vec![0x6f];
        push_key_int("id", 4242, &mut bytes);
        push_key_str("status", "SYNCHRONIZED", &mut bytes);
        push_key_str("label", &seal(&live, [9; 24], "web-01"), &mut bytes);
        close_obj(3, &mut bytes);
        let entries = vec![(idb_key(1), bytes)];
        let names = HashMap::from([(1u8, "host".to_owned())]);

        let with_stale = collect_records(&entries, &names, &stale);
        assert_eq!(with_stale.len(), 1, "the record survives the wrong key");
        assert_eq!(decrypted_field_count(&with_stale), 0);

        let found = collect_records(&entries, &names, &live);
        assert_eq!(decrypted_field_count(&found), 1);
        assert_eq!(found[0].db_name, "host");
        assert_eq!(found[0].termius_id, Id(4242.0));
        assert_eq!(found[0].decrypted["label"], Some(json!("web-01")));
    }

    #[test]
    fn deleted_and_failed_records_are_skipped() {
        let names = HashMap::from([(1u8, "hosts".to_owned())]);
        let entries = vec![
            stamped(1, None, "deleted"),
            stamped(2, None, "CREATE_FAILED"),
            stamped(3, None, "SYNCHRONIZED"),
        ];
        let found = collect_records(&entries, &names, &[0; 32]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].termius_id, Id(3.0));
    }

    #[test]
    fn db_names_come_from_utf16_metadata_rows() {
        let key = vec![0x00, 0x05, 0x00, 0x00, 0x32, 0x01, 0x00];
        let value: Vec<u8> = "hosts".encode_utf16().flat_map(u16::to_be_bytes).collect();
        let names = build_db_name_map(&[(key, value), (vec![0, 6, 0, 0, 0x32, 1, 0], vec![0])]);
        assert_eq!(names, HashMap::from([(5u8, "hosts".to_owned())]));
        assert_eq!(decode_idb_key(&[1, 2, 3, 4]), None);
    }

    #[test]
    fn record_signals_take_the_latest_stamp_and_highest_id() {
        let entries = vec![
            stamped(1, Some("2026-04-08T16:37:59Z"), "SYNCHRONIZED"),
            stamped(4242, Some("2026-05-25T10:07:45Z"), "SYNCHRONIZED"),
            stamped(300, Some("2026-01-02T03:04:05Z"), "SYNCHRONIZED"),
        ];
        let expected = crate::time::parse_ms("2026-05-25T10:07:45Z").unwrap();
        assert_eq!(
            record_signals(&entries),
            Signals {
                record_time: expected,
                highest_id: 4242.0
            }
        );
        assert_eq!(
            record_signals(&[stamped(77, None, "SYNCHRONIZED")]),
            Signals {
                record_time: 0.0,
                highest_id: 77.0
            }
        );
        assert_eq!(record_signals(&[]), Signals::default());
        assert_eq!(
            record_signals(&[stamped(9, Some("not-a-date"), "SYNCHRONIZED")]),
            Signals {
                record_time: 0.0,
                highest_id: 9.0
            }
        );
    }

    #[test]
    fn a_deletion_is_the_newest_stamp() {
        let live = [
            stamped(1, Some("2026-04-08T16:37:59Z"), "SYNCHRONIZED"),
            stamped(2, Some("2026-05-25T10:07:45Z"), "deleted"),
        ];
        let restored = [
            stamped(1, Some("2026-04-08T16:37:59Z"), "SYNCHRONIZED"),
            stamped(2, Some("2026-04-08T16:38:10Z"), "SYNCHRONIZED"),
        ];
        assert!(record_signals(&live).record_time > record_signals(&restored).record_time);
    }
}
