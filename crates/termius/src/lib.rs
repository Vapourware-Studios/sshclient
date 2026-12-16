//! Termius import: reads Termius's IndexedDB (a LevelDB store) and its
//! keychain key, and turns the account's hosts, keys and snippets into the
//! import preview. The Rust port of src/main/termiusImport.js.
//!
//! Every store on the machine is read with every key found, because a
//! replaced install leaves its store behind and a signed-out account leaves
//! its key; see `select` for how the pairings are ranked.

mod b64;
pub mod extract;
pub mod keychain;
pub mod locate;
pub mod preview;
pub mod records;
pub mod select;
mod time;
pub mod v8;

use serde_json::Value;

/// The `termius:preview` reply: one preview per account found, the
/// default first. Errors carry the same messages as termiusImport.js.
pub fn preview_termius_import() -> Result<Value, String> {
    let var = |name: &str| std::env::var(name).ok();
    let env = locate::Env {
        os: locate::Os::current(),
        home: std::env::home_dir().unwrap_or_default(),
        var: &var,
    };
    let dirs = locate::find_db_dirs(&env)?;
    let keys = keychain::fetch_master_keys(env.os, &keychain::run_program, var("SystemRoot"))?;
    let sources = extract::extract_sources(&dirs, &keys, extract::read_entries_from)?;
    Ok(extract::preview_json(&sources))
}
