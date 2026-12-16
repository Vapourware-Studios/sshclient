//! Where Termius keeps its IndexedDB store. The user-data folder depends on
//! the OS and on how Termius was installed (Store, Snap, Flatpak), and the
//! per-origin LevelDB folder name is Chromium's to choose, so both are
//! discovered rather than hardcoded.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

const TERMIUS_APP_DIR: &str = "Termius";
const STORE_PACKAGE_PREFIX: &str = "Crystalnix.Termius_";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    Mac,
    Linux,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else {
            Os::Linux
        }
    }
}

/// The parts of the environment discovery depends on, injectable for tests.
pub struct Env<'a> {
    pub os: Os,
    pub home: PathBuf,
    pub var: &'a dyn Fn(&str) -> Option<String>,
}

impl Env<'_> {
    fn path_var(&self, name: &str) -> Option<PathBuf> {
        (self.var)(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) {
        out.push(path);
    }
}

/// Every place a Termius user-data folder could plausibly be on this OS.
pub fn termius_data_dirs(env: &Env) -> Vec<PathBuf> {
    let home = &env.home;
    let mut out = Vec::new();
    match env.os {
        Os::Windows => {
            if let Some(appdata) = env.path_var("APPDATA") {
                push_unique(&mut out, appdata.join(TERMIUS_APP_DIR));
            }
            if let Some(local) = env.path_var("LOCALAPPDATA") {
                push_unique(&mut out, local.join(TERMIUS_APP_DIR));
                // The Store build's %APPDATA% is redirected into its package.
                for pkg in store_packages(&local.join("Packages")) {
                    let cache = pkg.join("LocalCache");
                    push_unique(&mut out, cache.join("Roaming").join(TERMIUS_APP_DIR));
                    push_unique(&mut out, cache.join("Local").join(TERMIUS_APP_DIR));
                }
            }
            push_unique(
                &mut out,
                home.join("AppData").join("Roaming").join(TERMIUS_APP_DIR),
            );
        }
        Os::Mac => {
            push_unique(
                &mut out,
                home.join("Library/Application Support")
                    .join(TERMIUS_APP_DIR),
            );
        }
        Os::Linux => {
            let config = env
                .path_var("XDG_CONFIG_HOME")
                .unwrap_or_else(|| home.join(".config"));
            push_unique(&mut out, config.join(TERMIUS_APP_DIR));
            push_unique(&mut out, home.join(".config").join(TERMIUS_APP_DIR));
            for sandbox in [
                "snap/termius-app/current/.config",
                "snap/termius-app/common/.config",
                ".var/app/com.termius.Termius/config",
            ] {
                push_unique(&mut out, home.join(sandbox).join(TERMIUS_APP_DIR));
            }
        }
    }
    out
}

fn store_packages(packages: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(packages) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(STORE_PACKAGE_PREFIX)
        })
        .map(|e| e.path())
        .collect()
}

/// `file__0` is the real store (Termius loads from file://), but the name
/// has changed across Chromium versions, hence a ranking.
pub fn rank_leveldb_name(name: &str) -> u8 {
    if name.starts_with("file__0") {
        0
    } else if name.starts_with("file__") {
        1
    } else if name.contains("termius") {
        2
    } else {
        3
    }
}

fn compare_names(a: &str, b: &str) -> Ordering {
    rank_leveldb_name(a)
        .cmp(&rank_leveldb_name(b))
        .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
        .then_with(|| a.cmp(b))
}

fn has_leveldb_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.ends_with(".ldb") || name.ends_with(".log")
        })
    })
}

/// The non-empty LevelDB stores inside one user-data folder, best first.
pub fn leveldb_dirs_in(data_dir: &Path) -> Vec<PathBuf> {
    let idb = data_dir.join("IndexedDB");
    let Ok(entries) = std::fs::read_dir(&idb) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".leveldb"))
        .collect();
    names.sort_by(|a, b| compare_names(a, b));
    names
        .into_iter()
        .map(|n| idb.join(n))
        .filter(|dir| dir.is_dir() && has_leveldb_files(dir))
        .collect()
}

pub fn db_candidates(env: &Env) -> Vec<PathBuf> {
    termius_data_dirs(env)
        .iter()
        .flat_map(|dir| leveldb_dirs_in(dir))
        .collect()
}

/// Every store on this machine, best guess first. A replaced install
/// leaves its store behind, so the caller reads them all.
pub fn find_db_dirs(env: &Env) -> Result<Vec<PathBuf>, String> {
    let candidates = db_candidates(env);
    if !candidates.is_empty() {
        return Ok(candidates);
    }
    let looked: Vec<String> = termius_data_dirs(env)
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    Err(format!(
        "Termius database not found. Looked for an IndexedDB store in:\n  {}",
        looked.join("\n  ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn linux_env<'a>(home: &Path, vars: &'a dyn Fn(&str) -> Option<String>) -> Env<'a> {
        Env {
            os: Os::Linux,
            home: home.to_path_buf(),
            var: vars,
        }
    }

    fn store(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("000003.log"), b"").unwrap();
    }

    #[test]
    fn the_file_origin_store_ranks_first() {
        let mut names = [
            "https_termius.com_0.indexeddb.leveldb",
            "chrome-extension_x_0.indexeddb.leveldb",
            "file__0.indexeddb.leveldb",
            "file__1.indexeddb.leveldb",
        ];
        names.sort_by(|a, b| compare_names(a, b));
        assert_eq!(names[0], "file__0.indexeddb.leveldb");
        assert_eq!(names[1], "file__1.indexeddb.leveldb");
        assert_eq!(names[3], "chrome-extension_x_0.indexeddb.leveldb");
    }

    #[test]
    fn finds_stores_under_xdg_config_and_skips_empty_ones() {
        let root = tempfile::tempdir().unwrap();
        let idb = root.path().join("Termius/IndexedDB");
        let real = idb.join("file__0.indexeddb.leveldb");
        store(&real);
        std::fs::create_dir_all(idb.join("https_termius.com_0.indexeddb.leveldb")).unwrap();
        let xdg = root.path().to_string_lossy().into_owned();
        let vars = move |name: &str| (name == "XDG_CONFIG_HOME").then(|| xdg.clone());
        let env = linux_env(&root.path().join("home"), &vars);
        assert_eq!(db_candidates(&env), [real]);
    }

    #[test]
    fn every_install_is_offered_not_just_the_first() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let stale = root
            .path()
            .join("xdg/Termius/IndexedDB/file__0.indexeddb.leveldb");
        let snap = home
            .join("snap/termius-app/current/.config/Termius/IndexedDB/file__0.indexeddb.leveldb");
        store(&stale);
        store(&snap);
        let xdg = root.path().join("xdg").to_string_lossy().into_owned();
        let vars = move |name: &str| (name == "XDG_CONFIG_HOME").then(|| xdg.clone());
        let found = find_db_dirs(&linux_env(&home, &vars)).unwrap();
        assert!(found.contains(&stale));
        assert!(found.contains(&snap));
    }

    #[test]
    fn says_where_it_looked_when_nothing_is_there() {
        let root = tempfile::tempdir().unwrap();
        let none = |_: &str| None;
        let err = find_db_dirs(&linux_env(root.path(), &none)).unwrap_err();
        assert!(
            err.starts_with("Termius database not found. Looked for an IndexedDB store in:\n  ")
        );
        assert!(err.contains(".var/app/com.termius.Termius/config/Termius"));
    }

    #[test]
    fn windows_includes_store_package_folders() {
        let root = tempfile::tempdir().unwrap();
        let local = root.path().join("Local");
        std::fs::create_dir_all(local.join("Packages/Crystalnix.Termius_abc")).unwrap();
        let vars: HashMap<&str, String> = HashMap::from([
            (
                "APPDATA",
                root.path().join("Roaming").to_string_lossy().into_owned(),
            ),
            ("LOCALAPPDATA", local.to_string_lossy().into_owned()),
        ]);
        let lookup = move |name: &str| vars.get(name).cloned();
        let env = Env {
            os: Os::Windows,
            home: root.path().join("home"),
            var: &lookup,
        };
        let dirs = termius_data_dirs(&env);
        assert_eq!(dirs[0], root.path().join("Roaming/Termius"));
        assert!(
            dirs.contains(
                &local.join("Packages/Crystalnix.Termius_abc/LocalCache/Roaming/Termius")
            )
        );
        assert_eq!(
            dirs.last().unwrap(),
            &root.path().join("home/AppData/Roaming/Termius")
        );
    }
}
