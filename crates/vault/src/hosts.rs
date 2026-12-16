//! Saved hosts. Each row is one encrypted JSON object; the list the renderer
//! sees never carries the password or passphrase, only whether one is set.

use std::path::Path;

use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};

use crate::error::{Result, VaultError};
use crate::js::{number_value, pick, spread, string_or_empty, to_js_string, to_number, truthy};
use crate::store::{StoredRow, Vault, new_id, now_ms};

const SECRET_FIELDS: [&str; 2] = ["password", "passphrase"];
const DEFAULT_PORT: f64 = 22.0;
const MAX_PORT: f64 = 65_535.0;

fn null_if_falsy(data: &Map<String, Value>, field: &str) -> Value {
    pick(data, field).unwrap_or(Value::Null)
}

/// The renderer's view of a host, as listHosts built it.
fn summary(id: &str, data: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert(
        "label".into(),
        pick(data, "label").unwrap_or_else(|| json!("")),
    );
    for field in ["host", "port", "username"] {
        if let Some(value) = data.get(field) {
            out.insert(field.into(), value.clone());
        }
    }
    for field in ["privateKeyPath", "keyId"] {
        if let Some(value) = pick(data, field) {
            out.insert(field.into(), value);
        }
    }
    out.insert(
        "flags".into(),
        pick(data, "flags").unwrap_or_else(|| json!("")),
    );
    for field in ["color", "icon", "lastConnectedAt"] {
        out.insert(field.into(), null_if_falsy(data, field));
    }
    out.insert("hasPassword".into(), json!(truthy(data.get("password"))));
    out.insert(
        "hasPassphrase".into(),
        json!(truthy(data.get("passphrase"))),
    );
    out.insert(
        "hasPrivateKey".into(),
        json!(truthy(data.get("privateKeyPath"))),
    );
    Value::Object(out)
}

/// An edit that leaves a secret blank keeps the stored one.
fn without_blank_secrets(host: &Map<String, Value>) -> Map<String, Value> {
    let mut copy = host.clone();
    for field in SECRET_FIELDS {
        if !truthy(copy.get(field)) {
            copy.remove(field);
        }
    }
    copy
}

fn validate(host: &Map<String, Value>) -> Vec<String> {
    let mut errors = Vec::new();
    if string_or_empty(host.get("host")).trim().is_empty() {
        errors.push("Host is required".to_owned());
    }
    if string_or_empty(host.get("username")).trim().is_empty() {
        errors.push("Username is required".to_owned());
    }
    let port = to_number(host.get("port"));
    if port.fract() != 0.0 || !(1.0..=MAX_PORT).contains(&port) {
        errors.push("Port must be an integer between 1 and 65535".to_owned());
    }
    if truthy(host.get("privateKeyPath"))
        && !Path::new(&to_js_string(host.get("privateKeyPath"))).exists()
    {
        errors.push("Private key file does not exist".to_owned());
    }
    if !truthy(host.get("password"))
        && !truthy(host.get("privateKeyPath"))
        && !truthy(host.get("keyId"))
    {
        errors.push("A password, a private key, or a Keychain key is required".to_owned());
    }
    // The same parser the connection uses, so a host can never be saved with
    // flags that would be rejected the moment it is connected.
    if truthy(host.get("flags")) {
        let flags = to_js_string(host.get("flags"));
        errors.extend(
            ssh_core::flags::parse_flags(&flags, ssh_core::flags::default_agent_socket).errors,
        );
    }
    errors
}

/// The object stored for a host, field for field what saveHost wrote.
fn stored_payload(merged: &Map<String, Value>) -> Value {
    let mut payload = Map::new();
    payload.insert(
        "label".into(),
        pick(merged, "label").unwrap_or_else(|| json!("")),
    );
    payload.insert(
        "host".into(),
        merged.get("host").cloned().unwrap_or(Value::Null),
    );
    let port = to_number(merged.get("port"));
    let port = if port == 0.0 || port.is_nan() {
        DEFAULT_PORT
    } else {
        port
    };
    payload.insert("port".into(), number_value(port));
    payload.insert(
        "username".into(),
        merged.get("username").cloned().unwrap_or(Value::Null),
    );
    for field in ["privateKeyPath", "keyId"] {
        if let Some(value) = pick(merged, field) {
            payload.insert(field.into(), value);
        }
    }
    payload.insert(
        "flags".into(),
        pick(merged, "flags").unwrap_or_else(|| json!("")),
    );
    for field in ["color", "icon", "lastConnectedAt"] {
        if let Some(value) = pick(merged, field) {
            payload.insert(field.into(), value);
        }
    }
    for field in SECRET_FIELDS {
        if let Some(value) = pick(merged, field) {
            payload.insert(field.into(), value);
        }
    }
    Value::Object(payload)
}

impl Vault {
    fn host_row(&self, id: &str) -> Result<Option<StoredRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT * FROM hosts WHERE id = ?",
                [id],
                StoredRow::from_row,
            )
            .optional()?)
    }

    pub fn list_hosts(&self) -> Result<Vec<Value>> {
        self.key()?;
        let rows = {
            let mut stmt = self
                .conn
                .prepare("SELECT * FROM hosts ORDER BY created_at ASC")?;
            stmt.query_map([], StoredRow::from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        rows.iter()
            .map(|row| Ok(summary(&row.id, &self.open_row(&row.sealed)?)))
            .collect()
    }

    /// The full stored host, secrets included, as `{ id, ...data }`.
    pub fn get_host_secret(&self, id: &str) -> Result<Option<Map<String, Value>>> {
        self.key()?;
        let Some(row) = self.host_row(id)? else {
            return Ok(None);
        };
        let mut out = Map::new();
        out.insert("id".into(), json!(row.id));
        out.extend(self.open_row(&row.sealed)?);
        Ok(Some(out))
    }

    /// Creates a host, or updates the one named by `host.id`. Fields left
    /// out keep their stored values; blank secrets keep the stored secret.
    pub fn save_host(&self, host: &Value) -> Result<Vec<Value>> {
        self.key()?;
        let host = host
            .as_object()
            .ok_or_else(|| VaultError::invalid("Host data is required"))?;
        let existing_row = match host.get("id").filter(|id| truthy(Some(id))) {
            Some(id) => self.host_row(&to_js_string(Some(id)))?,
            None => None,
        };
        let existing = match &existing_row {
            Some(row) => self.open_row(&row.sealed)?,
            None => Map::new(),
        };
        let merged = spread(&existing, &without_blank_secrets(host));
        let errors = validate(&merged);
        if !errors.is_empty() {
            return Err(VaultError::invalid(errors.join("; ")));
        }

        let now = now_ms();
        let (id, created_at) = match &existing_row {
            Some(row) => (row.id.clone(), row.created_at),
            None => (new_id(), now),
        };
        let sealed = self.seal(&stored_payload(&merged))?;
        self.conn.execute(
            "INSERT INTO hosts (id, data_iv, data_auth_tag, data_ciphertext, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               data_iv = excluded.data_iv,
               data_auth_tag = excluded.data_auth_tag,
               data_ciphertext = excluded.data_ciphertext,
               updated_at = excluded.updated_at",
            params![id, sealed.iv, sealed.auth_tag, sealed.ciphertext, created_at, now],
        )?;
        self.list_hosts()
    }

    pub fn duplicate_host(&self, id: &str) -> Result<Vec<Value>> {
        self.key()?;
        let row = self
            .host_row(id)?
            .ok_or_else(|| VaultError::invalid("Host not found"))?;
        let mut data = self.open_row(&row.sealed)?;
        let base = if truthy(data.get("label")) {
            to_js_string(data.get("label"))
        } else {
            to_js_string(data.get("host"))
        };
        data.insert("label".into(), json!(format!("{base} copy")));
        let sealed = self.seal(&Value::Object(data))?;
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO hosts (id, data_iv, data_auth_tag, data_ciphertext, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![new_id(), sealed.iv, sealed.auth_tag, sealed.ciphertext, now, now],
        )?;
        self.list_hosts()
    }

    pub fn delete_host(&self, id: &str) -> Result<Vec<Value>> {
        self.key()?;
        self.conn.execute("DELETE FROM hosts WHERE id = ?", [id])?;
        self.list_hosts()
    }
}
