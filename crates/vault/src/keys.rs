//! The Keychain: SSH key pairs stored in the vault. The list never carries
//! the private half; `get_key_secret` does, for connecting and revealing.

use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{Result, VaultError};
use crate::js::{pick, truthy};
use crate::store::{StoredRow, Vault, new_id, now_ms};

/// A key pair to store, as keys:generate and keys:import produce it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NewKey {
    pub name: String,
    #[serde(rename = "type")]
    pub key_type: String,
    pub bits: Option<u32>,
    pub private: String,
    pub public: String,
    pub passphrase: Option<String>,
    pub fingerprint: String,
}

fn summary(row: &StoredRow, data: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), json!(row.id));
    for field in ["name", "type", "bits", "public", "fingerprint"] {
        if let Some(value) = data.get(field) {
            out.insert(field.into(), value.clone());
        }
    }
    out.insert("color".into(), pick(data, "color").unwrap_or(Value::Null));
    out.insert(
        "hasPassphrase".into(),
        json!(truthy(data.get("passphrase"))),
    );
    out.insert("createdAt".into(), json!(row.created_at));
    Value::Object(out)
}

impl Vault {
    fn key_row(&self, id: &str) -> Result<Option<StoredRow>> {
        Ok(self
            .conn
            .query_row("SELECT * FROM keys WHERE id = ?", [id], StoredRow::from_row)
            .optional()?)
    }

    pub fn list_keys(&self) -> Result<Vec<Value>> {
        self.key()?;
        let rows = {
            let mut stmt = self
                .conn
                .prepare("SELECT * FROM keys ORDER BY created_at ASC")?;
            stmt.query_map([], StoredRow::from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        rows.iter()
            .map(|row| Ok(summary(row, &self.open_row(&row.sealed)?)))
            .collect()
    }

    pub fn save_key(&self, key: &NewKey) -> Result<Vec<Value>> {
        self.key()?;
        if key.name.is_empty() || key.private.is_empty() || key.public.is_empty() {
            return Err(VaultError::invalid("Key name and material are required"));
        }
        let mut payload = Map::new();
        payload.insert("name".into(), json!(key.name));
        payload.insert("type".into(), json!(key.key_type));
        if let Some(bits) = key.bits {
            payload.insert("bits".into(), json!(bits));
        }
        payload.insert("private".into(), json!(key.private));
        payload.insert("public".into(), json!(key.public));
        if let Some(passphrase) = key.passphrase.as_ref().filter(|p| !p.is_empty()) {
            payload.insert("passphrase".into(), json!(passphrase));
        }
        payload.insert("fingerprint".into(), json!(key.fingerprint));

        let sealed = self.seal(&Value::Object(payload))?;
        self.conn.execute(
            "INSERT INTO keys (id, data_iv, data_auth_tag, data_ciphertext, created_at)
             VALUES (?, ?, ?, ?, ?)",
            params![
                new_id(),
                sealed.iv,
                sealed.auth_tag,
                sealed.ciphertext,
                now_ms()
            ],
        )?;
        self.list_keys()
    }

    /// The full stored key, private half included, as `{ id, ...data }`.
    pub fn get_key_secret(&self, id: &str) -> Result<Option<Map<String, Value>>> {
        self.key()?;
        let Some(row) = self.key_row(id)? else {
            return Ok(None);
        };
        let mut out = Map::new();
        out.insert("id".into(), json!(row.id));
        out.extend(self.open_row(&row.sealed)?);
        Ok(Some(out))
    }

    pub fn delete_key(&self, id: &str) -> Result<Vec<Value>> {
        self.key()?;
        self.conn.execute("DELETE FROM keys WHERE id = ?", [id])?;
        self.list_keys()
    }

    pub fn set_key_color(&self, id: &str, color: Option<&Value>) -> Result<Vec<Value>> {
        self.key()?;
        let row = self
            .key_row(id)?
            .ok_or_else(|| VaultError::invalid("Key not found"))?;
        let mut data = self.open_row(&row.sealed)?;
        match color.filter(|c| truthy(Some(c))) {
            Some(color) => {
                data.insert("color".into(), color.clone());
            }
            None => {
                data.remove("color");
            }
        }
        let sealed = self.seal(&Value::Object(data))?;
        self.conn.execute(
            "UPDATE keys SET data_iv = ?, data_auth_tag = ?, data_ciphertext = ? WHERE id = ?",
            params![sealed.iv, sealed.auth_tag, sealed.ciphertext, id],
        )?;
        self.list_keys()
    }
}
