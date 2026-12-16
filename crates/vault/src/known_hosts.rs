//! Trusted SSH host keys. Stored in the clear (they are public keys) and
//! readable while the vault is locked, as in vault.js.

use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use crate::error::Result;
use crate::store::{Vault, now_ms};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownHost {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
    pub first_seen: i64,
}

impl Vault {
    pub fn get_known_host_key(&self, host: &str, port: u16) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT fingerprint FROM known_hosts WHERE host = ? AND port = ?",
                params![host, port],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn list_known_hosts(&self) -> Result<Vec<KnownHost>> {
        let mut stmt = self.conn.prepare(
            "SELECT host, port, fingerprint, first_seen FROM known_hosts ORDER BY LOWER(host), port",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(KnownHost {
                    host: row.get(0)?,
                    port: row.get(1)?,
                    fingerprint: row.get(2)?,
                    first_seen: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Trusts `fingerprint` for `host:port`, replacing any previous key but
    /// keeping when the host was first seen.
    pub fn trust_host_key(&self, host: &str, port: u16, fingerprint: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO known_hosts (host, port, fingerprint, first_seen) VALUES (?, ?, ?, ?)
             ON CONFLICT(host, port) DO UPDATE SET fingerprint = excluded.fingerprint",
            params![host, port, fingerprint, now_ms()],
        )?;
        Ok(())
    }

    pub fn delete_known_host(&self, host: &str, port: u16) -> Result<Vec<KnownHost>> {
        self.conn.execute(
            "DELETE FROM known_hosts WHERE host = ? AND port = ?",
            params![host, port],
        )?;
        self.list_known_hosts()
    }
}
