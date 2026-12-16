//! Snippets and session recordings: encrypted rows listed newest first as
//! `{ id, ...data, createdAt, updatedAt }`.

use rusqlite::params;
use serde_json::{Map, Value, json};

use crate::error::{Result, VaultError};
use crate::js::{string_or_empty, to_js_string, to_number, truthy};
use crate::store::{StoredRow, Vault, new_id, now_ms};

#[derive(Debug, Clone, Copy)]
enum Table {
    Snippets,
    SessionHistory,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Self::Snippets => "snippets",
            Self::SessionHistory => "session_history",
        }
    }
}

impl Vault {
    fn list_table(&self, table: Table) -> Result<Vec<Value>> {
        self.key()?;
        let rows = {
            let mut stmt = self.conn.prepare(&format!(
                "SELECT * FROM {} ORDER BY created_at DESC",
                table.name()
            ))?;
            stmt.query_map([], StoredRow::from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        rows.iter()
            .map(|row| {
                let mut out = Map::new();
                out.insert("id".into(), json!(row.id));
                out.extend(self.open_row(&row.sealed)?);
                out.insert("createdAt".into(), json!(row.created_at));
                if let Some(updated_at) = row.updated_at {
                    out.insert("updatedAt".into(), json!(updated_at));
                }
                Ok(Value::Object(out))
            })
            .collect()
    }

    pub fn list_snippets(&self) -> Result<Vec<Value>> {
        self.list_table(Table::Snippets)
    }

    pub fn save_snippet(&self, snippet: &Value) -> Result<Vec<Value>> {
        self.key()?;
        let empty = Map::new();
        let snippet = snippet.as_object().unwrap_or(&empty);
        let name = string_or_empty(snippet.get("name")).trim().to_owned();
        let command = string_or_empty(snippet.get("command"));
        if name.is_empty() || command.trim().is_empty() {
            return Err(VaultError::invalid("Snippet name and command are required"));
        }
        let id = if truthy(snippet.get("id")) {
            to_js_string(snippet.get("id"))
        } else {
            new_id()
        };
        let targets: Vec<Value> = snippet
            .get("targets")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter(|v| v.is_string()).cloned().collect())
            .unwrap_or_default();

        let mut payload = Map::new();
        payload.insert("name".into(), json!(name));
        payload.insert("command".into(), json!(command));
        payload.insert("targets".into(), Value::Array(targets));
        if truthy(snippet.get("color")) {
            payload.insert("color".into(), json!(to_js_string(snippet.get("color"))));
        }
        if snippet.get("runLocal") == Some(&Value::Bool(true)) {
            payload.insert("runLocal".into(), json!(true));
        }

        let sealed = self.seal(&Value::Object(payload))?;
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO snippets VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET data_iv=excluded.data_iv, data_auth_tag=excluded.data_auth_tag,
             data_ciphertext=excluded.data_ciphertext, updated_at=excluded.updated_at",
            params![id, sealed.iv, sealed.auth_tag, sealed.ciphertext, now, now],
        )?;
        self.list_snippets()
    }

    pub fn delete_snippet(&self, id: &str) -> Result<Vec<Value>> {
        self.key()?;
        self.conn
            .execute("DELETE FROM snippets WHERE id = ?", [id])?;
        self.list_snippets()
    }

    pub fn list_session_history(&self) -> Result<Vec<Value>> {
        self.list_table(Table::SessionHistory)
    }

    /// Stores a finished recording; returns its id.
    pub fn save_session_history(&self, recording: &Value) -> Result<String> {
        self.key()?;
        let empty = Map::new();
        let fields = recording.as_object().unwrap_or(&empty);
        let id = if truthy(fields.get("id")) {
            to_js_string(fields.get("id"))
        } else {
            new_id()
        };
        let started_at = to_number(fields.get("startedAt"));
        let created_at = if truthy(fields.get("startedAt")) && started_at.is_finite() {
            started_at as i64
        } else {
            now_ms()
        };
        let sealed = self.seal(recording)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO session_history VALUES (?, ?, ?, ?, ?)",
            params![
                id,
                sealed.iv,
                sealed.auth_tag,
                sealed.ciphertext,
                created_at
            ],
        )?;
        Ok(id)
    }

    pub fn delete_session_history(&self, id: &str) -> Result<Vec<Value>> {
        self.key()?;
        self.conn
            .execute("DELETE FROM session_history WHERE id = ?", [id])?;
        self.list_session_history()
    }
}
