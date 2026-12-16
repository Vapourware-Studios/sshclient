//! What the sync engine needs from the vault, as in vault.js: every record's
//! decrypted payload, id-preserving upserts and deletes for records coming
//! from the server, the per-record sync state, and the vault key and salt
//! for wrapping the sync key.

use rusqlite::params;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::crypto::{self, Key, Sealed};
use crate::error::{Result, VaultError};
use crate::store::{StoredRow, Vault, now_ms};

pub const KNOWN_HOST: &str = "known_host";

/// The record types kept in encrypted tables, and whether each table has
/// an `updated_at` column. Session history never syncs.
const SYNC_TABLES: [(&str, &str, bool); 3] = [
    ("host", "hosts", true),
    ("key", "keys", false),
    ("snippet", "snippets", true),
];

/// One local record as the sync engine sees it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SyncItem {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    pub payload: Value,
}

/// What the server last confirmed for one record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    pub payload_hash: String,
    pub server_version: i64,
}

fn table_for(kind: &str) -> Result<(&'static str, bool)> {
    SYNC_TABLES
        .iter()
        .find(|(name, _, _)| *name == kind)
        .map(|(_, table, has_updated_at)| (*table, *has_updated_at))
        .ok_or_else(|| VaultError::invalid(format!("Unknown sync record type: {kind}")))
}

/// Known hosts have no id of their own; their sync id is a hash of the
/// address.
pub fn known_host_sync_id(host: &str, port: u16) -> String {
    let digest = Sha256::digest(format!("{host}:{port}").as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex[..32].to_owned()
}

/// JavaScript's `value || fallback` for a timestamp.
fn timestamp_or(value: Option<&Value>, fallback: i64) -> i64 {
    match value.and_then(Value::as_f64) {
        Some(n) if n != 0.0 && n.is_finite() => n as i64,
        _ => fallback,
    }
}

fn required_str<'a>(payload: &'a Map<String, Value>, field: &str) -> Result<&'a str> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| VaultError::invalid(format!("Sync record is missing {field}")))
}

fn port_of(payload: &Map<String, Value>) -> Result<u16> {
    payload
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .ok_or_else(|| VaultError::invalid("Sync record has an invalid port"))
}

impl Vault {
    pub fn sync_enumerate(&self) -> Result<Vec<SyncItem>> {
        self.key()?;
        let mut out = Vec::new();
        for (kind, table, _) in SYNC_TABLES {
            let rows = {
                let mut stmt = self.conn.prepare(&format!("SELECT * FROM {table}"))?;
                stmt.query_map([], StoredRow::from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            for row in rows {
                let mut payload = self.open_row(&row.sealed)?;
                payload.insert("createdAt".into(), json!(row.created_at));
                if let Some(updated_at) = row.updated_at {
                    payload.insert("updatedAt".into(), json!(updated_at));
                }
                out.push(SyncItem {
                    kind: kind.to_owned(),
                    id: row.id,
                    payload: Value::Object(payload),
                });
            }
        }
        for known in self.list_known_hosts()? {
            out.push(SyncItem {
                kind: KNOWN_HOST.to_owned(),
                id: known_host_sync_id(&known.host, known.port),
                payload: serde_json::to_value(&known)?,
            });
        }
        Ok(out)
    }

    /// Writes a record that arrived from the server under its own id.
    pub fn sync_apply(&self, kind: &str, id: &str, payload: &Value) -> Result<()> {
        self.key()?;
        let empty = Map::new();
        let payload = payload.as_object().unwrap_or(&empty);
        if kind == KNOWN_HOST {
            self.conn.execute(
                "INSERT INTO known_hosts (host, port, fingerprint, first_seen) VALUES (?, ?, ?, ?)
                 ON CONFLICT(host, port) DO UPDATE SET fingerprint = excluded.fingerprint",
                params![
                    required_str(payload, "host")?,
                    port_of(payload)?,
                    required_str(payload, "fingerprint")?,
                    timestamp_or(payload.get("firstSeen"), now_ms()),
                ],
            )?;
            return Ok(());
        }
        let (table, has_updated_at) = table_for(kind)?;
        let mut data = payload.clone();
        let created_at = timestamp_or(data.shift_remove("createdAt").as_ref(), now_ms());
        let updated_at = timestamp_or(data.shift_remove("updatedAt").as_ref(), created_at);
        let sealed = self.seal(&Value::Object(data))?;
        if has_updated_at {
            self.conn.execute(
                &format!(
                    "INSERT INTO {table} (id, data_iv, data_auth_tag, data_ciphertext, created_at, updated_at)
                     VALUES (?, ?, ?, ?, ?, ?)
                     ON CONFLICT(id) DO UPDATE SET
                       data_iv = excluded.data_iv, data_auth_tag = excluded.data_auth_tag,
                       data_ciphertext = excluded.data_ciphertext, updated_at = excluded.updated_at"
                ),
                params![id, sealed.iv, sealed.auth_tag, sealed.ciphertext, created_at, updated_at],
            )?;
        } else {
            self.conn.execute(
                &format!(
                    "INSERT INTO {table} (id, data_iv, data_auth_tag, data_ciphertext, created_at)
                     VALUES (?, ?, ?, ?, ?)
                     ON CONFLICT(id) DO UPDATE SET
                       data_iv = excluded.data_iv, data_auth_tag = excluded.data_auth_tag,
                       data_ciphertext = excluded.data_ciphertext"
                ),
                params![
                    id,
                    sealed.iv,
                    sealed.auth_tag,
                    sealed.ciphertext,
                    created_at
                ],
            )?;
        }
        Ok(())
    }

    pub fn sync_delete_local(&self, kind: &str, id: &str) -> Result<()> {
        self.key()?;
        if kind == KNOWN_HOST {
            let found = self
                .list_known_hosts()?
                .into_iter()
                .find(|known| known_host_sync_id(&known.host, known.port) == id);
            if let Some(known) = found {
                self.conn.execute(
                    "DELETE FROM known_hosts WHERE host = ? AND port = ?",
                    params![known.host, known.port],
                )?;
            }
            return Ok(());
        }
        let (table, _) = table_for(kind)?;
        self.conn
            .execute(&format!("DELETE FROM {table} WHERE id = ?"), [id])?;
        Ok(())
    }

    pub fn sync_state_all(&self) -> Result<Vec<SyncState>> {
        let mut stmt = self
            .conn
            .prepare("SELECT type, id, payload_hash, server_version FROM sync_state")?;
        let rows = stmt
            .query_map([], |row| {
                Ok(SyncState {
                    kind: row.get(0)?,
                    id: row.get(1)?,
                    payload_hash: row.get(2)?,
                    server_version: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn sync_state_set(
        &self,
        kind: &str,
        id: &str,
        payload_hash: &str,
        server_version: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_state (type, id, payload_hash, server_version) VALUES (?, ?, ?, ?)
             ON CONFLICT(type, id) DO UPDATE SET payload_hash = excluded.payload_hash,
               server_version = excluded.server_version",
            params![kind, id, payload_hash, server_version],
        )?;
        Ok(())
    }

    pub fn sync_state_delete(&self, kind: &str, id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM sync_state WHERE type = ? AND id = ?",
            params![kind, id],
        )?;
        Ok(())
    }

    pub fn sync_state_clear(&self) -> Result<()> {
        self.conn.execute_batch("DELETE FROM sync_state")?;
        Ok(())
    }

    /// The vault salt, reused as the KDF salt for the sync key.
    pub fn salt_bytes(&self) -> Result<Option<Vec<u8>>> {
        self.get_meta("salt")?
            .map(|salt| crypto::decode_salt(&salt))
            .transpose()
    }

    pub fn wrap_with_vault_key(&self, value: &Value) -> Result<Sealed> {
        self.seal(value)
    }

    pub fn unwrap_with_vault_key(&self, sealed: &Sealed) -> Result<Value> {
        crypto::open(self.key()?, sealed)
    }
}

pub fn wrap_with_key(key: &Key, value: &Value) -> Result<Sealed> {
    crypto::seal(key, value)
}

pub fn unwrap_with_key(key: &Key, sealed: &Sealed) -> Result<Value> {
    crypto::open(key, sealed)
}
