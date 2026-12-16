//! Bringing a user's data over from the Electron build: the vault (hosts,
//! keys, snippets, history, known hosts, linked account), the feedback
//! prompt's state, and the renderer settings Electron kept in Chromium's
//! localStorage (theme, glass, privacy, view modes).
//!
//! The Electron folder is only ever read. Its vault is copied (with its
//! write-ahead log) into a staging folder here, checked, and only then moved
//! into place; a vault this build already had is renamed aside, not deleted.
//! When this build has no vault yet the import just happens; when it has
//! one, the user is asked first, once.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const VAULT_FILE: &str = vault::FILE_NAME;
const WAL_SUFFIX: &str = "-wal";
const SHM_SUFFIX: &str = "-shm";
const FEEDBACK_FILE: &str = "feedback-state.json";
const MARKER_FILE: &str = "electron-import.json";
const SETTINGS_FILE: &str = "electron-settings.json";
const STAGING_DIR: &str = ".electron-import";
const BACKUP_INFIX: &str = ".before-electron-import-";
const LOCAL_STORAGE_DIR: &str = "Local Storage/leveldb";
const SETTINGS_PREFIX: &str = "sshclient.";
const APPLIED_KEY: &str = "sshclient.electronImport";

/// The folder names Electron may have used for this app's userData: the
/// packaged product name, then the package name dev runs use.
const ELECTRON_DIR_NAMES: [&str; 2] = ["SSH Client", "sshclient"];
/// Pages the Electron renderer was served from: packaged, then dev.
const ELECTRON_ORIGINS: [&str; 2] = ["file://", "http://localhost:5173"];

/// Points the import at another Electron folder (e.g. a copy).
const SOURCE_VAR: &str = "SSHCLIENT_ELECTRON_DATA_DIR";
/// `off` disables the import; `ask` asks again even after an earlier answer.
const MODE_VAR: &str = "SSHCLIENT_ELECTRON_IMPORT";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Nothing,
    /// This build has no vault: import without asking.
    Import(PathBuf),
    /// This build has its own vault: ask before replacing it.
    Ask(PathBuf),
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The Electron folder holding a vault, the most recently used when there
/// are two.
pub fn find_source(config_dir: Option<&Path>) -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match env_value(SOURCE_VAR) {
        Some(dir) => vec![PathBuf::from(dir)],
        None => {
            let base = config_dir?;
            ELECTRON_DIR_NAMES.iter().map(|n| base.join(n)).collect()
        }
    };
    candidates
        .into_iter()
        .filter(|dir| dir.join(VAULT_FILE).is_file())
        .max_by_key(|dir| {
            let vault = dir.join(VAULT_FILE);
            modified(&vault).max(modified(&sibling(&vault, WAL_SUFFIX)))
        })
}

fn has_vault(dir: &Path) -> bool {
    if !dir.join(VAULT_FILE).is_file() {
        return false;
    }
    vault::Vault::open(dir)
        .and_then(|v| v.exists())
        .unwrap_or(false)
}

/// Decides what to do at startup, before this build opens its vault.
pub fn plan(target: &Path, config_dir: Option<&Path>) -> Plan {
    let mode = env_value(MODE_VAR).unwrap_or_default();
    if mode == "off" {
        return Plan::Nothing;
    }
    if target.join(MARKER_FILE).exists() && mode != "ask" {
        return Plan::Nothing;
    }
    let Some(source) = find_source(config_dir) else {
        return Plan::Nothing;
    };
    if source == target {
        return Plan::Nothing;
    }
    if has_vault(target) {
        Plan::Ask(source)
    } else {
        Plan::Import(source)
    }
}

fn copy_if_present(from: &Path, to: &Path) -> io::Result<bool> {
    if !from.is_file() {
        return Ok(false);
    }
    fs::copy(from, to)?;
    Ok(true)
}

fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

fn decode_utf16le(bytes: &[u8]) -> Option<String> {
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    String::from_utf16(&units).ok()
}

/// Chromium stores each localStorage string with a one-byte encoding tag:
/// 1 for Latin-1, 0 for UTF-16LE.
fn decode_storage_string(bytes: &[u8]) -> Option<String> {
    match bytes.split_first()? {
        (1, rest) => Some(decode_latin1(rest)),
        (0, rest) => decode_utf16le(rest),
        _ => None,
    }
}

/// This app's `sshclient.*` settings from Chromium localStorage entries,
/// from the first origin that has any.
pub fn settings_from_local_storage(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<(String, String)> {
    for origin in ELECTRON_ORIGINS {
        let mut prefix = format!("_{origin}").into_bytes();
        prefix.push(0);
        let mut found: Vec<(String, String)> = entries
            .iter()
            .filter_map(|(key, value)| {
                let key = decode_storage_string(key.strip_prefix(prefix.as_slice())?)?;
                let value = decode_storage_string(value)?;
                key.starts_with(SETTINGS_PREFIX).then_some((key, value))
            })
            .collect();
        if !found.is_empty() {
            found.sort();
            return found;
        }
    }
    Vec::new()
}

fn read_settings(source: &Path) -> Vec<(String, String)> {
    leveldb::read_dir(&source.join(LOCAL_STORAGE_DIR))
        .map(|entries| settings_from_local_storage(&entries))
        .unwrap_or_default()
}

/// Copies the Electron vault into a staging folder under `target` and
/// checks it. Nothing in `target` itself changes.
pub fn stage(source: &Path, target: &Path) -> Result<PathBuf, String> {
    let staging = target.join(STAGING_DIR);
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|e| format!("could not clear staging: {e}"))?;
    }
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let from = source.join(VAULT_FILE);
    let to = staging.join(VAULT_FILE);
    fs::copy(&from, &to).map_err(|e| format!("could not copy the vault: {e}"))?;
    copy_if_present(&sibling(&from, WAL_SUFFIX), &sibling(&to, WAL_SUFFIX))
        .map_err(|e| format!("could not copy the vault log: {e}"))?;

    {
        // Opening folds the copied log in; closing writes it back.
        let copy = vault::Vault::open(&staging).map_err(|e| e.to_string())?;
        if !copy.quick_check().map_err(|e| e.to_string())? {
            return Err("the copied vault failed its integrity check".into());
        }
        if !copy.exists().map_err(|e| e.to_string())? {
            return Err("the old vault was never set up".into());
        }
    }

    copy_if_present(&source.join(FEEDBACK_FILE), &staging.join(FEEDBACK_FILE))
        .map_err(|e| e.to_string())?;
    let settings = json!({
        "id": now_ms().to_string(),
        "entries": read_settings(source),
    });
    fs::write(staging.join(SETTINGS_FILE), settings.to_string()).map_err(|e| e.to_string())?;
    Ok(staging)
}

/// Renames each existing file to its backup name. Returns the
/// (original, backup) pairs that moved, so they can be put back.
fn move_aside(paths: &[PathBuf], stamp: &str) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut moved = Vec::new();
    for path in paths.iter().filter(|path| path.exists()) {
        let backup = sibling(path, &format!("{BACKUP_INFIX}{stamp}"));
        if let Err(err) = fs::rename(path, &backup) {
            restore(&moved);
            return Err(format!("could not set the old vault aside: {err}"));
        }
        moved.push((path.clone(), backup));
    }
    Ok(moved)
}

fn restore(moved: &[(PathBuf, PathBuf)]) {
    for (original, backup) in moved {
        if let Err(err) = fs::rename(backup, original) {
            eprintln!(
                "[import] could not restore {}: {err}",
                original.to_string_lossy()
            );
        }
    }
}

/// Moves a staged import into `target`. The vault must not be open here.
/// If the swap fails, the vault that was there is put back.
pub fn commit(staging: &Path, target: &Path, source: &Path) -> Result<(), String> {
    let stamp = now_ms().to_string();
    let vault_path = target.join(VAULT_FILE);
    let moved = move_aside(
        &[
            sibling(&vault_path, WAL_SUFFIX),
            sibling(&vault_path, SHM_SUFFIX),
            vault_path.clone(),
        ],
        &stamp,
    )?;
    if let Err(err) = fs::rename(staging.join(VAULT_FILE), &vault_path) {
        restore(&moved);
        return Err(format!("could not move the vault into place: {err}"));
    }
    if !target.join(FEEDBACK_FILE).exists() {
        let _ = copy_if_present(&staging.join(FEEDBACK_FILE), &target.join(FEEDBACK_FILE));
    }
    let _ = fs::rename(staging.join(SETTINGS_FILE), target.join(SETTINGS_FILE));
    let _ = fs::remove_dir_all(staging);
    write_marker(target, "imported", source);
    Ok(())
}

fn write_marker(target: &Path, status: &str, source: &Path) {
    let marker = json!({
        "status": status,
        "source": source.to_string_lossy(),
        "at": now_ms().to_string(),
    });
    if let Err(err) = fs::write(target.join(MARKER_FILE), marker.to_string()) {
        eprintln!("[import] could not record the import: {err}");
    }
}

/// The user chose to keep this build's vault: do not ask again.
pub fn decline(target: &Path, source: &Path) {
    write_marker(target, "declined", source);
}

/// JavaScript that writes imported settings into this webview's
/// localStorage, once per import.
pub fn settings_script(target: &Path) -> Option<String> {
    let raw = fs::read_to_string(target.join(SETTINGS_FILE)).ok()?;
    let settings: Value = serde_json::from_str(&raw).ok()?;
    if settings["entries"].as_array().is_none_or(Vec::is_empty) {
        return None;
    }
    Some(format!(
        "(() => {{ try {{ const s = {settings}; \
         if (localStorage.getItem('{APPLIED_KEY}') === s.id) return; \
         for (const [k, v] of s.entries) localStorage.setItem(k, v); \
         localStorage.setItem('{APPLIED_KEY}', s.id); }} catch {{}} }})();"
    ))
}

/// Stages and commits in one go, for when the vault is not open.
pub fn import_now(source: &Path, target: &Path) -> Result<(), String> {
    let staging = stage(source, target)?;
    commit(&staging, target, source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vault::Vault;

    const PASSWORD: &str = "correct horse battery";

    fn electron_dir(root: &Path) -> PathBuf {
        let dir = root.join("electron");
        fs::create_dir_all(&dir).unwrap();
        let mut vault = Vault::open(&dir).unwrap();
        vault.setup(PASSWORD).unwrap();
        vault
            .save_host(
                &json!({ "host": "example.com", "port": 22, "username": "demo", "password": "pw" }),
            )
            .unwrap();
        fs::write(dir.join(FEEDBACK_FILE), r#"{"connCount":3}"#).unwrap();
        dir
    }

    fn storage_entry(origin: &str, key: &str, value: &str) -> (Vec<u8>, Vec<u8>) {
        let mut k = format!("_{origin}").into_bytes();
        k.push(0);
        k.push(1);
        k.extend(key.bytes());
        let mut v = vec![0u8];
        v.extend(value.encode_utf16().flat_map(u16::to_le_bytes));
        (k, v)
    }

    #[test]
    fn settings_come_from_the_packaged_origin_first() {
        let entries = vec![
            storage_entry("file://", "sshclient.theme", r#"{"themeId":"nord"}"#),
            storage_entry("file://", "other.app", "x"),
            storage_entry("http://localhost:5173", "sshclient.theme", "dev"),
            (b"META:file://".to_vec(), b"meta".to_vec()),
        ];
        assert_eq!(
            settings_from_local_storage(&entries),
            [(
                "sshclient.theme".to_owned(),
                r#"{"themeId":"nord"}"#.to_owned()
            )]
        );
        let dev_only = vec![storage_entry(
            "http://localhost:5173",
            "sshclient.view.hosts",
            "list",
        )];
        assert_eq!(settings_from_local_storage(&dev_only)[0].1, "list");
    }

    #[test]
    fn a_fresh_build_imports_and_leaves_electron_untouched() {
        let root = tempfile::tempdir().unwrap();
        let source = electron_dir(root.path());
        let target = root.path().join("tauri");
        fs::create_dir_all(&target).unwrap();
        // SAFETY: the only test in this crate that reads or writes this var.
        unsafe { std::env::set_var(SOURCE_VAR, &source) };

        assert_eq!(plan(&target, None), Plan::Import(source.clone()));
        import_now(&source, &target).unwrap();

        let mut imported = Vault::open(&target).unwrap();
        imported.unlock(PASSWORD).unwrap();
        assert_eq!(imported.list_hosts().unwrap()[0]["host"], "example.com");
        assert!(target.join(FEEDBACK_FILE).exists());
        assert!(!target.join(STAGING_DIR).exists());
        // Answered once: not offered again.
        assert_eq!(plan(&target, None), Plan::Nothing);
        unsafe { std::env::remove_var(SOURCE_VAR) };

        let mut original = Vault::open(&source).unwrap();
        original.unlock(PASSWORD).unwrap();
        assert_eq!(original.list_hosts().unwrap().len(), 1);
    }

    #[test]
    fn an_existing_vault_is_asked_about_and_kept_as_a_backup() {
        let root = tempfile::tempdir().unwrap();
        let source = electron_dir(root.path());
        let target = root.path().join("tauri");
        fs::create_dir_all(&target).unwrap();
        Vault::open(&target)
            .unwrap()
            .setup("another password")
            .unwrap();

        assert!(has_vault(&target));
        import_now(&source, &target).unwrap();
        let backups = fs::read_dir(&target)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("vault.sqlite.before-electron-import-")
            })
            .count();
        assert!(backups > 0);
        let mut imported = Vault::open(&target).unwrap();
        assert!(imported.unlock(PASSWORD).is_ok());
    }

    #[test]
    fn a_damaged_copy_is_refused_before_anything_moves() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("electron");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join(VAULT_FILE), b"not a database").unwrap();
        let target = root.path().join("tauri");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join(VAULT_FILE), b"keep me").unwrap();

        assert!(import_now(&source, &target).is_err());
        assert_eq!(fs::read(target.join(VAULT_FILE)).unwrap(), b"keep me");
    }

    #[test]
    fn a_failed_swap_puts_the_old_vault_back() {
        let root = tempfile::tempdir().unwrap();
        let source = electron_dir(root.path());
        let target = root.path().join("tauri");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join(VAULT_FILE), b"keep me").unwrap();
        fs::write(sibling(&target.join(VAULT_FILE), WAL_SUFFIX), b"wal").unwrap();

        let staging = stage(&source, &target).unwrap();
        fs::remove_file(staging.join(VAULT_FILE)).unwrap();

        assert!(commit(&staging, &target, &source).is_err());
        assert_eq!(fs::read(target.join(VAULT_FILE)).unwrap(), b"keep me");
        assert_eq!(
            fs::read(sibling(&target.join(VAULT_FILE), WAL_SUFFIX)).unwrap(),
            b"wal"
        );
        assert!(!target.join(MARKER_FILE).exists());
    }

    #[test]
    fn the_settings_script_applies_once_per_import() {
        let root = tempfile::tempdir().unwrap();
        assert!(settings_script(root.path()).is_none());
        fs::write(
            root.path().join(SETTINGS_FILE),
            json!({ "id": "7", "entries": [["sshclient.theme", "{\"themeId\":\"nord\"}"]] })
                .to_string(),
        )
        .unwrap();
        let script = settings_script(root.path()).unwrap();
        assert!(script.contains("sshclient.electronImport"));
        assert!(script.contains(r#"[["sshclient.theme","{\"themeId\":\"nord\"}"]]"#));
    }
}
