//! Reads every store with every key, ranks the pairings and builds one
//! preview per account found, the default first.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::keychain::MasterKey;
use crate::preview::build_preview;
use crate::records::{
    Entry, build_db_name_map, collect_records, decrypted_field_count, record_signals,
};
use crate::select::{Attempt, select_sources};

/// Copies a store aside (the LOCK file stays behind) and reads it there,
/// so a running Termius is never in the way.
pub fn read_entries_from(dir: &Path) -> Result<Vec<Entry>, String> {
    let temp = tempfile::Builder::new()
        .prefix(&format!("sshclient-termius-ldb-{}-", std::process::id()))
        .tempdir()
        .map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "LOCK" || std::fs::copy(entry.path(), temp.path().join(&name)).is_err() {
            continue;
        }
        files.push(name);
    }
    if files.is_empty() {
        return Err("No files copied from Termius db dir".into());
    }
    let mut tables = Vec::new();
    for name in files
        .into_iter()
        .filter(|n| n.ends_with(".ldb") || n.ends_with(".log"))
    {
        let bytes = std::fs::read(temp.path().join(&name)).map_err(|e| e.to_string())?;
        tables.push((name, bytes));
    }
    let mut entries = leveldb::latest_entries(&tables);
    // LevelDB's own order, so ids and local ids come out the same each time.
    entries.sort();
    Ok(entries)
}

/// The selected sources, best first.
pub fn extract_sources(
    dirs: &[PathBuf],
    keys: &[MasterKey],
    read: impl Fn(&Path) -> Result<Vec<Entry>, String>,
) -> Result<Vec<Attempt>, String> {
    let mut attempts = Vec::new();
    let mut total_entries = 0;
    let mut opened = 0;
    let mut last_error = None;
    for dir in dirs {
        let entries = match read(dir) {
            Ok(entries) => entries,
            Err(err) => {
                last_error = Some(err);
                continue;
            }
        };
        opened += 1;
        total_entries += entries.len();
        attempts.extend(attempts_for(dir, &entries, keys));
    }
    if opened == 0 {
        return Err(unreadable(dirs, last_error));
    }
    let sources: Vec<Attempt> = select_sources(&attempts)
        .into_iter()
        .map(|i| attempts[i].clone())
        .filter(|s| !s.records.is_empty())
        .collect();
    if sources.is_empty() {
        return Err(format!(
            "Extracted 0 records from {total_entries} leveldb entries. Termius's IndexedDB schema may have changed, or Termius is not installed / not logged in on this machine."
        ));
    }
    Ok(sources)
}

fn attempts_for(dir: &Path, entries: &[Entry], keys: &[MasterKey]) -> Vec<Attempt> {
    let names = build_db_name_map(entries);
    let signals = record_signals(entries);
    keys.iter()
        .enumerate()
        .map(|(key_index, key)| {
            let records = collect_records(entries, &names, &key.bytes);
            Attempt {
                score: decrypted_field_count(&records),
                records,
                record_time: signals.record_time,
                highest_id: signals.highest_id,
                key_index,
                service: key.service.clone(),
                dir: dir.to_path_buf(),
            }
        })
        .collect()
}

fn unreadable(dirs: &[PathBuf], last_error: Option<String>) -> String {
    let tried: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    let last = last_error
        .map(|e| format!("\nLast error: {e}"))
        .unwrap_or_default();
    format!(
        "Termius database could not be read. Tried:\n  {}{last}",
        tried.join("\n  ")
    )
}

/// `{ ...sources[0], sources }`: the default account's preview at the top
/// level, every account under `sources`.
pub fn preview_json(sources: &[Attempt]) -> Value {
    let list: Vec<Value> = sources
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut source = json!({
                "id": i,
                "service": s.service,
                "dbPath": s.dir.display().to_string(),
                "newestActivity": (s.record_time > 0.0).then(|| crate::v8::number(s.record_time)),
            });
            let preview = serde_json::to_value(build_preview(&s.records)).unwrap_or_default();
            if let (Some(out), Value::Object(fields)) = (source.as_object_mut(), preview) {
                out.extend(fields);
            }
            source
        })
        .collect();
    let mut top = list.first().cloned().unwrap_or_else(|| json!({}));
    if let Some(obj) = top.as_object_mut() {
        obj.insert("sources".into(), Value::Array(list));
    }
    top
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::records::tests::{idb_key, seal};
    use crate::v8::tests::*;

    fn name_row(db_id: u8, name: &str) -> Entry {
        let value = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
        (vec![0, db_id, 0, 0, 0x32, 1, 0], value)
    }

    fn host_row(key: &[u8; 32], id: i64, address: &str) -> Entry {
        let mut bytes = vec![0x6f];
        push_key_int("id", id, &mut bytes);
        push_key_str("status", "SYNCHRONIZED", &mut bytes);
        push_key_str("address", &seal(key, [4; 24], address), &mut bytes);
        close_obj(3, &mut bytes);
        let mut k = idb_key(1);
        k.push(id as u8);
        (k, bytes)
    }

    fn master(fill: u8, service: &str) -> MasterKey {
        MasterKey {
            bytes: [fill; 32],
            service: service.into(),
        }
    }

    #[test]
    fn two_accounts_give_two_sources_default_first() {
        let (a, b) = ([1u8; 32], [2u8; 32]);
        let read = |dir: &Path| -> Result<Vec<Entry>, String> {
            Ok(match dir.to_str().unwrap() {
                "/a" => vec![name_row(1, "hosts"), host_row(&a, 1, "a.example.com")],
                _ => vec![name_row(1, "hosts"), host_row(&b, 2, "192.0.2.4")],
            })
        };
        let dirs = [PathBuf::from("/b"), PathBuf::from("/a")];
        let sources = extract_sources(
            &dirs,
            &[master(1, "termius-app"), master(2, "Termius")],
            read,
        )
        .unwrap();
        let preview = preview_json(&sources);
        assert_eq!(preview["dbPath"], "/a");
        assert_eq!(preview["service"], "termius-app");
        assert_eq!(preview["connections"][0]["host"], "a.example.com");
        assert_eq!(preview["newestActivity"], Value::Null);
        assert_eq!(preview["sources"].as_array().unwrap().len(), 2);
        assert_eq!(preview["sources"][1]["id"], 1);
        assert_eq!(preview["sources"][1]["connections"][0]["host"], "192.0.2.4");
    }

    #[test]
    fn reports_unreadable_and_empty_stores() {
        let dirs = [PathBuf::from("/x")];
        let fail = |_: &Path| Err("boom".to_owned());
        assert_eq!(
            extract_sources(&dirs, &[master(1, "termius-app")], fail).unwrap_err(),
            "Termius database could not be read. Tried:\n  /x\nLast error: boom"
        );
        let empty = |_: &Path| Ok(vec![name_row(1, "hosts")]);
        assert!(
            extract_sources(&dirs, &[master(1, "termius-app")], empty)
                .unwrap_err()
                .starts_with("Extracted 0 records from 1 leveldb entries.")
        );
    }

    #[test]
    fn a_store_with_nothing_to_copy_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("LOCK"), b"").unwrap();
        assert_eq!(
            read_entries_from(dir.path()).unwrap_err(),
            "No files copied from Termius db dir"
        );
    }
}
