//! `fs:*`: the local side of the SFTP browser.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::{Value, json};

use crate::state::{empty_reply, reply};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LocalEntry {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    size: u64,
    mtime: f64,
}

/// A name that stays inside the directory it is created in.
fn assert_safe_local_name(name: &str) -> Result<&str, String> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err("Unsafe file name".into());
    }
    Ok(name)
}

fn entry(dir: &Path, dirent: &std::fs::DirEntry) -> LocalEntry {
    let name = dirent.file_name().to_string_lossy().into_owned();
    let file_type = dirent.file_type().ok();
    let mut kind = match file_type {
        Some(t) if t.is_dir() => "dir",
        Some(t) if t.is_symlink() => "link",
        _ => "file",
    };
    let (mut size, mut mtime) = (0, 0.0);
    // Follow links: a link to a folder browses like a folder.
    if let Ok(meta) = std::fs::metadata(dir.join(&name)) {
        if meta.is_dir() {
            kind = "dir";
        }
        size = meta.len();
        mtime = meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    }
    LocalEntry {
        name,
        kind,
        size,
        mtime,
    }
}

/// Folders first, then by name ignoring case, like `localeCompare`.
fn compare(a: &LocalEntry, b: &LocalEntry) -> Ordering {
    (b.kind == "dir")
        .cmp(&(a.kind == "dir"))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.name.cmp(&b.name))
}

pub fn list_dir(dir: &Path) -> std::io::Result<Vec<LocalEntry>> {
    let mut entries = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|dirent| entry(dir, &dirent))
        .collect::<Vec<_>>();
    entries.sort_by(compare);
    Ok(entries)
}

/// Removes a file, a link (not what it points to) or a whole folder.
pub fn delete_path(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[tauri::command]
pub fn fs_home() -> Value {
    json!({ "path": std::env::home_dir().unwrap_or_default() })
}

#[tauri::command]
pub async fn fs_list(path: PathBuf) -> Result<Value, String> {
    let entries = tauri::async_runtime::spawn_blocking(move || list_dir(&path))
        .await
        .map_err(|e| e.to_string())?;
    Ok(reply("entries", entries))
}

#[tauri::command]
pub async fn fs_mkdir(dir_path: PathBuf, name: String) -> Value {
    let result = assert_safe_local_name(&name)
        .and_then(|name| std::fs::create_dir(dir_path.join(name)).map_err(|e| e.to_string()));
    empty_reply(result)
}

#[tauri::command]
pub async fn fs_rename(dir_path: PathBuf, old_name: String, new_name: String) -> Value {
    let result = assert_safe_local_name(&old_name)
        .and(assert_safe_local_name(&new_name))
        .and_then(|_| {
            std::fs::rename(dir_path.join(&old_name), dir_path.join(&new_name))
                .map_err(|e| e.to_string())
        });
    empty_reply(result)
}

#[tauri::command]
pub async fn fs_delete(path: PathBuf) -> Result<Value, String> {
    let result = tauri::async_runtime::spawn_blocking(move || delete_path(&path))
        .await
        .map_err(|e| e.to_string())?;
    Ok(empty_reply(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_names_are_refused() {
        for name in ["", ".", "..", "a/b", "a\\b"] {
            assert!(assert_safe_local_name(name).is_err(), "{name:?}");
        }
        assert!(assert_safe_local_name("ok.txt").is_ok());
    }

    #[test]
    fn listing_puts_folders_first_and_ignores_case() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.txt"), "12345").unwrap();
        std::fs::write(dir.path().join("A.txt"), "").unwrap();
        std::fs::create_dir(dir.path().join("zdir")).unwrap();
        let names: Vec<_> = list_dir(dir.path())
            .unwrap()
            .into_iter()
            .map(|e| (e.name, e.kind))
            .collect();
        assert_eq!(
            names,
            vec![
                ("zdir".into(), "dir"),
                ("A.txt".into(), "file"),
                ("b.txt".into(), "file")
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_link_keeps_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep.txt"), "x").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let listed = list_dir(dir.path()).unwrap();
        assert!(listed.iter().any(|e| e.name == "link" && e.kind == "dir"));

        delete_path(&link).unwrap();
        assert!(target.join("keep.txt").exists());
        delete_path(&target).unwrap();
        assert!(!target.exists());
    }
}
