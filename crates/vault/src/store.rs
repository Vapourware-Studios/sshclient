//! The vault file itself: schema, master password, lock state and the
//! helpers every record type shares. Same SQLite layout as vault.js, so a
//! vault written by either build opens in the other.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Map, Value, json};

use crate::crypto::{self, Key, SALT_LEN, Sealed};
use crate::error::{Result, VaultError};

pub const FILE_NAME: &str = "vault.sqlite";
const MIN_PASSWORD_LEN: usize = 8;
const BUSY_TIMEOUT_MS: u64 = 5_000;
const VERIFIER_CHECK: &str = "vault-ok";
const ENCRYPTED_TABLES: [&str; 4] = ["hosts", "keys", "snippets", "session_history"];

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS vault_meta (
      key TEXT PRIMARY KEY,
      value TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS known_hosts (
      host TEXT NOT NULL,
      port INTEGER NOT NULL,
      fingerprint TEXT NOT NULL,
      first_seen INTEGER NOT NULL,
      PRIMARY KEY (host, port)
    );
";

const RECORD_TABLES: &str = "
    CREATE TABLE IF NOT EXISTS hosts (
      id TEXT PRIMARY KEY,
      data_iv TEXT NOT NULL,
      data_auth_tag TEXT NOT NULL,
      data_ciphertext TEXT NOT NULL,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS keys (
      id TEXT PRIMARY KEY,
      data_iv TEXT NOT NULL,
      data_auth_tag TEXT NOT NULL,
      data_ciphertext TEXT NOT NULL,
      created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS snippets (
      id TEXT PRIMARY KEY, data_iv TEXT NOT NULL, data_auth_tag TEXT NOT NULL,
      data_ciphertext TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS session_history (
      id TEXT PRIMARY KEY, data_iv TEXT NOT NULL, data_auth_tag TEXT NOT NULL,
      data_ciphertext TEXT NOT NULL, created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS sync_state (
      type TEXT NOT NULL, id TEXT NOT NULL,
      payload_hash TEXT NOT NULL, server_version INTEGER NOT NULL,
      PRIMARY KEY (type, id)
    );
";

pub struct Vault {
    pub(crate) conn: Connection,
    pub(crate) key: Option<Key>,
}

/// An encrypted row as stored: the sealed payload plus its timestamps.
pub(crate) struct StoredRow {
    pub id: String,
    pub sealed: Sealed,
    pub created_at: i64,
    pub updated_at: Option<i64>,
}

impl StoredRow {
    /// Reads `id, data_iv, data_auth_tag, data_ciphertext, created_at` and,
    /// when the query selected it, `updated_at`.
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            sealed: Sealed {
                iv: row.get("data_iv")?,
                auth_tag: row.get("data_auth_tag")?,
                ciphertext: row.get("data_ciphertext")?,
            },
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at").ok(),
        })
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// JavaScript's `password.length` counts UTF-16 code units.
fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn check_new_password(password: &str) -> Result<()> {
    if js_length(password) < MIN_PASSWORD_LEN {
        return Err(VaultError::invalid(
            "Master password must be at least 8 characters",
        ));
    }
    Ok(())
}

fn verifier_value() -> Value {
    json!({ "check": VERIFIER_CHECK })
}

/// Keys derived for a password change, before anything is rewritten.
pub struct PasswordChange {
    current_key: Key,
    new_key: Key,
    new_salt: [u8; SALT_LEN],
}

impl PasswordChange {
    /// The new key, for wrapping data that lives outside the vault (the
    /// sync key) before the change is committed.
    pub fn new_key(&self) -> &Key {
        &self.new_key
    }

    pub fn new_salt(&self) -> &[u8] {
        &self.new_salt
    }
}

impl Vault {
    /// Opens (or creates) `vault.sqlite` in `dir`.
    pub fn open(dir: &Path) -> Result<Self> {
        let conn = Connection::open(dir.join(FILE_NAME))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        if needs_legacy_rename(&conn)? {
            conn.execute_batch("ALTER TABLE hosts RENAME TO hosts_legacy")?;
        }
        conn.execute_batch(RECORD_TABLES)?;
        Ok(Self { conn, key: None })
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM vault_meta WHERE key = ?", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO vault_meta (key, value) VALUES (?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// SQLite's own consistency check, for a vault file copied from
    /// elsewhere before it replaces this one.
    pub fn quick_check(&self) -> Result<bool> {
        let verdict: String = self
            .conn
            .query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        Ok(verdict == "ok")
    }

    pub fn exists(&self) -> Result<bool> {
        Ok(self.get_meta("salt")?.is_some())
    }

    pub fn is_unlocked(&self) -> bool {
        self.key.is_some()
    }

    pub fn lock(&mut self) {
        self.key = None;
    }

    pub(crate) fn key(&self) -> Result<&Key> {
        self.key.as_ref().ok_or(VaultError::Locked)
    }

    pub(crate) fn seal(&self, value: &Value) -> Result<Sealed> {
        crypto::seal(self.key()?, value)
    }

    /// Decrypts a stored row to its JSON object.
    pub(crate) fn open_row(&self, sealed: &Sealed) -> Result<Map<String, Value>> {
        match crypto::open(self.key()?, sealed)? {
            Value::Object(map) => Ok(map),
            _ => Err(VaultError::Crypto("record is not an object".into())),
        }
    }

    fn salt(&self) -> Result<Vec<u8>> {
        let salt = self
            .get_meta("salt")?
            .ok_or_else(|| VaultError::invalid("Vault not set up"))?;
        crypto::decode_salt(&salt)
    }

    fn verifies(&self, key: &Key) -> Result<bool> {
        let raw = self
            .get_meta("verifier")?
            .ok_or_else(|| VaultError::invalid("Vault not set up"))?;
        let sealed: Sealed = serde_json::from_str(&raw)?;
        Ok(crypto::open(key, &sealed).is_ok())
    }

    fn write_verifier(&self, key: &Key, salt: &[u8]) -> Result<()> {
        let verifier = crypto::seal(key, &verifier_value())?;
        self.set_meta("salt", &crypto::encode_salt(salt))?;
        self.set_meta("verifier", &serde_json::to_string(&verifier)?)?;
        Ok(())
    }

    pub fn setup(&mut self, password: &str) -> Result<()> {
        check_new_password(password)?;
        if self.exists()? {
            return Err(VaultError::invalid("Vault already exists"));
        }
        let salt: [u8; SALT_LEN] = crypto::random_bytes()?;
        let key = crypto::derive_key(password, &salt)?;
        self.write_verifier(&key, &salt)?;
        self.key = Some(key);
        Ok(())
    }

    pub fn unlock(&mut self, password: &str) -> Result<()> {
        if !self.exists()? {
            return Err(VaultError::invalid("Vault not set up"));
        }
        let key = crypto::derive_key(password, &self.salt()?)?;
        if !self.verifies(&key)? {
            return Err(VaultError::invalid("Incorrect password"));
        }
        self.key = Some(key);
        self.migrate_legacy_hosts()
    }

    /// Checks the current password and derives the new key. Nothing is
    /// written until [`Vault::commit_password_change`].
    pub fn prepare_password_change(&self, current: &str, new: &str) -> Result<PasswordChange> {
        self.key()?;
        check_new_password(new)?;
        let current_key = crypto::derive_key(current, &self.salt()?)?;
        if !self.verifies(&current_key)? {
            return Err(VaultError::invalid("Incorrect current password"));
        }
        let new_salt: [u8; SALT_LEN] = crypto::random_bytes()?;
        let new_key = crypto::derive_key(new, &new_salt)?;
        Ok(PasswordChange {
            current_key,
            new_key,
            new_salt,
        })
    }

    /// Re-encrypts every record and secret under the new key, all or nothing.
    pub fn commit_password_change(&mut self, change: PasswordChange) -> Result<()> {
        self.key()?;
        let tx = self.conn.unchecked_transaction()?;
        for table in ENCRYPTED_TABLES {
            reencrypt_table(&tx, table, &change.current_key, &change.new_key)?;
        }
        reencrypt_meta(&tx, &change.current_key, &change.new_key)?;
        let verifier = crypto::seal(&change.new_key, &verifier_value())?;
        for (key, value) in [
            ("salt", crypto::encode_salt(&change.new_salt)),
            ("verifier", serde_json::to_string(&verifier)?),
        ] {
            tx.execute(
                "INSERT INTO vault_meta (key, value) VALUES (?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        tx.commit()?;
        self.key = Some(change.new_key);
        Ok(())
    }

    pub fn change_password(&mut self, current: &str, new: &str) -> Result<()> {
        let change = self.prepare_password_change(current, new)?;
        self.commit_password_change(change)
    }

    /// Stores a JSON blob in `vault_meta`, encrypted with the vault key;
    /// `None` removes it.
    pub fn meta_set_secret(&self, key: &str, value: Option<&Value>) -> Result<()> {
        self.key()?;
        match value {
            None => {
                self.conn
                    .execute("DELETE FROM vault_meta WHERE key = ?", [key])?;
            }
            Some(value) => {
                let sealed = self.seal(value)?;
                self.set_meta(key, &serde_json::to_string(&sealed)?)?;
            }
        }
        Ok(())
    }

    /// The secret stored under `key`; unreadable blobs read as absent.
    pub fn meta_get_secret(&self, key: &str) -> Result<Option<Value>> {
        let vault_key = self.key()?;
        let Some(raw) = self.get_meta(key)? else {
            return Ok(None);
        };
        Ok(serde_json::from_str::<Sealed>(&raw)
            .ok()
            .and_then(|sealed| crypto::open(vault_key, &sealed).ok()))
    }

    /// Hosts saved by the first releases kept secrets in separate columns.
    /// They move into the current table the first time the vault unlocks.
    fn migrate_legacy_hosts(&self) -> Result<()> {
        let has_legacy: bool = self.conn.query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'hosts_legacy'",
            [],
            |row| row.get(0),
        )?;
        if !has_legacy {
            return Ok(());
        }
        let key = self.key()?;
        let rows = {
            let mut stmt = self.conn.prepare("SELECT * FROM hosts_legacy")?;
            stmt.query_map([], LegacyHost::from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for legacy in rows {
            let payload = legacy.payload(key);
            let sealed = crypto::seal(key, &payload)?;
            self.conn.execute(
                "INSERT INTO hosts (id, data_iv, data_auth_tag, data_ciphertext, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO NOTHING",
                params![
                    legacy.id,
                    sealed.iv,
                    sealed.auth_tag,
                    sealed.ciphertext,
                    legacy.created_at,
                    legacy.updated_at
                ],
            )?;
        }
        self.conn.execute_batch("DROP TABLE hosts_legacy")?;
        Ok(())
    }
}

fn needs_legacy_rename(conn: &Connection) -> Result<bool> {
    let mut stmt = conn.prepare("PRAGMA table_info('hosts')")?;
    let columns = stmt
        .query_map([], |row| row.get::<_, String>("name"))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(!columns.is_empty() && !columns.iter().any(|c| c == "data_ciphertext"))
}

fn reencrypt_table(conn: &Connection, table: &str, from: &Key, to: &Key) -> Result<()> {
    let rows = {
        let mut stmt = conn.prepare(&format!(
            "SELECT id, data_iv, data_auth_tag, data_ciphertext, created_at FROM {table}"
        ))?;
        stmt.query_map([], StoredRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for row in rows {
        let data = crypto::open(from, &row.sealed)?;
        let sealed = crypto::seal(to, &data)?;
        conn.execute(
            &format!(
                "UPDATE {table} SET data_iv = ?, data_auth_tag = ?, data_ciphertext = ? WHERE id = ?"
            ),
            params![sealed.iv, sealed.auth_tag, sealed.ciphertext, row.id],
        )?;
    }
    Ok(())
}

/// Encrypted blobs in `vault_meta` (sync tokens and keys). Anything that is
/// not one, or that does not open with the current key, is left alone.
fn reencrypt_meta(conn: &Connection, from: &Key, to: &Key) -> Result<()> {
    let entries = {
        let mut stmt = conn.prepare("SELECT key, value FROM vault_meta")?;
        stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (key, value) in entries {
        if key == "salt" || key == "verifier" {
            continue;
        }
        let Ok(sealed) = serde_json::from_str::<Sealed>(&value) else {
            continue;
        };
        if sealed.iv.is_empty() || sealed.auth_tag.is_empty() || sealed.ciphertext.is_empty() {
            continue;
        }
        let Ok(data) = crypto::open(from, &sealed) else {
            continue;
        };
        let resealed = serde_json::to_string(&crypto::seal(to, &data)?)?;
        conn.execute(
            "UPDATE vault_meta SET value = ? WHERE key = ?",
            params![resealed, key],
        )?;
    }
    Ok(())
}

struct LegacyHost {
    id: String,
    label: Option<String>,
    host: Option<String>,
    port: Option<i64>,
    username: Option<String>,
    private_key_path: Option<String>,
    secret: Option<Sealed>,
    created_at: i64,
    updated_at: i64,
}

impl LegacyHost {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let text = |name: &str| row.get::<_, Option<String>>(name).ok().flatten();
        let secret = match (
            text("secret_iv"),
            text("secret_auth_tag"),
            text("secret_ciphertext"),
        ) {
            (Some(iv), Some(auth_tag), Some(ciphertext)) if !ciphertext.is_empty() => {
                Some(Sealed {
                    iv,
                    auth_tag,
                    ciphertext,
                })
            }
            _ => None,
        };
        let created_at = row
            .get::<_, Option<i64>>("created_at")
            .ok()
            .flatten()
            .unwrap_or(0);
        Ok(Self {
            id: row.get("id")?,
            label: text("label"),
            host: text("host"),
            port: row.get::<_, Option<i64>>("port").ok().flatten(),
            username: text("username"),
            private_key_path: text("private_key_path"),
            secret,
            created_at,
            updated_at: row
                .get::<_, Option<i64>>("updated_at")
                .ok()
                .flatten()
                .unwrap_or(created_at),
        })
    }

    fn payload(&self, key: &Key) -> Value {
        let secret = self
            .secret
            .as_ref()
            .and_then(|sealed| crypto::open(key, sealed).ok())
            .unwrap_or_else(|| json!({}));
        let mut payload = Map::new();
        payload.insert(
            "label".into(),
            json!(self.label.clone().unwrap_or_default()),
        );
        payload.insert("host".into(), json!(self.host));
        payload.insert("port".into(), json!(self.port));
        payload.insert("username".into(), json!(self.username));
        if let Some(path) = self.private_key_path.as_ref().filter(|p| !p.is_empty()) {
            payload.insert("privateKeyPath".into(), json!(path));
        }
        for field in ["password", "passphrase"] {
            if let Some(value) = crate::js::pick(secret.as_object().unwrap_or(&Map::new()), field) {
                payload.insert(field.into(), value);
            }
        }
        Value::Object(payload)
    }
}
