//! `keys:*`: the Keychain handlers from main.js. Generation and parsing
//! happen in ssh-core; the vault stores the result.

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::State;
use vault::NewKey;

use crate::state::{AppState, error_reply, reply, with_vault};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateSpec {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "type")]
    key_type: String,
    #[serde(default)]
    bits: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSpec {
    #[serde(default)]
    name: String,
    #[serde(default)]
    private_key: String,
    #[serde(default)]
    public_key: Option<String>,
    #[serde(default)]
    passphrase: Option<String>,
}

/// `Number(bits)`: the size picker may send a number or a string.
fn parse_bits(bits: Option<&Value>) -> Option<u32> {
    match bits? {
        Value::Number(n) => n.as_u64().and_then(|b| u32::try_from(b).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn generate(spec: &GenerateSpec) -> Result<NewKey, String> {
    let key =
        ssh_core::keys::generate_key(&spec.name, &spec.key_type, parse_bits(spec.bits.as_ref()))
            .map_err(|err| err.to_string())?;
    Ok(NewKey {
        name: spec.name.trim().to_owned(),
        key_type: key.key_type,
        bits: key.bits,
        private: key.private_key,
        public: key.public_key.trim().to_owned(),
        passphrase: None,
        fingerprint: key.fingerprint,
    })
}

fn import(spec: &ImportSpec) -> Result<NewKey, String> {
    let passphrase = spec.passphrase.as_deref().filter(|p| !p.is_empty());
    let key = ssh_core::keys::import_key(
        &spec.name,
        &spec.private_key,
        spec.public_key.as_deref(),
        passphrase,
    )
    .map_err(|err| err.to_string())?;
    Ok(NewKey {
        name: spec.name.trim().to_owned(),
        key_type: key.key_type,
        bits: key.bits,
        private: spec.private_key.trim().to_owned(),
        public: key.public_key,
        passphrase: passphrase.map(str::to_owned),
        fingerprint: key.fingerprint,
    })
}

#[tauri::command]
pub async fn keys_list(state: State<'_, AppState>) -> Result<Value, String> {
    with_vault(&state.vault, |vault| reply("keys", vault.list_keys())).await
}

#[tauri::command]
pub async fn keys_generate(
    state: State<'_, AppState>,
    spec: GenerateSpec,
) -> Result<Value, String> {
    // RSA 4096 takes a moment; keep it off the async runtime too.
    let generated = tauri::async_runtime::spawn_blocking(move || generate(&spec))
        .await
        .map_err(|err| err.to_string())?;
    match generated {
        Ok(key) => with_vault(&state.vault, move |vault| {
            reply("keys", vault.save_key(&key))
        })
        .await
        .map(|reply| state.changed(reply)),
        Err(err) => Ok(error_reply(err)),
    }
}

#[tauri::command]
pub async fn keys_import(state: State<'_, AppState>, spec: ImportSpec) -> Result<Value, String> {
    match import(&spec) {
        Ok(key) => with_vault(&state.vault, move |vault| {
            reply("keys", vault.save_key(&key))
        })
        .await
        .map(|reply| state.changed(reply)),
        Err(err) => Ok(error_reply(err)),
    }
}

#[tauri::command]
pub async fn keys_delete(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("keys", vault.delete_key(&id))
    })
    .await
    .map(|reply| state.changed(reply))
}

#[tauri::command]
pub async fn keys_set_color(
    state: State<'_, AppState>,
    id: String,
    color: Option<Value>,
) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| {
        reply("keys", vault.set_key_color(&id, color.as_ref()))
    })
    .await
    .map(|reply| state.changed(reply))
}

#[tauri::command]
pub async fn keys_reveal(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    with_vault(&state.vault, move |vault| match vault.get_key_secret(&id) {
        Ok(Some(key)) => json!({
            "private": key.get("private").cloned().unwrap_or(Value::Null),
            "hasPassphrase": key.get("passphrase").is_some_and(|p| p.as_str().is_some_and(|s| !s.is_empty())),
        }),
        Ok(None) => error_reply("Key not found"),
        Err(err) => error_reply(err),
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_accept_numbers_and_strings() {
        assert_eq!(parse_bits(Some(&json!(4096))), Some(4096));
        assert_eq!(parse_bits(Some(&json!("384"))), Some(384));
        assert_eq!(parse_bits(Some(&json!(null))), None);
        assert_eq!(parse_bits(None), None);
    }

    #[test]
    fn generated_keys_are_ready_to_store() {
        let key = generate(&GenerateSpec {
            name: "  demo key ".into(),
            key_type: "ed25519".into(),
            bits: None,
        })
        .unwrap();
        assert_eq!(key.name, "demo key");
        assert_eq!(key.key_type, "ed25519");
        assert!(key.public.starts_with("ssh-ed25519 "));
        assert!(key.fingerprint.starts_with("SHA256:"));
    }

    #[test]
    fn import_keeps_the_pasted_private_key() {
        let generated = generate(&GenerateSpec {
            name: "demo".into(),
            key_type: "ed25519".into(),
            bits: None,
        })
        .unwrap();
        let imported = import(&ImportSpec {
            name: "imported".into(),
            private_key: format!("\n{}\n", generated.private),
            public_key: None,
            passphrase: Some(String::new()),
        })
        .unwrap();
        assert_eq!(imported.private, generated.private.trim());
        assert_eq!(imported.fingerprint, generated.fingerprint);
        assert_eq!(imported.passphrase, None);
    }

    #[test]
    fn bad_input_reports_the_electron_message() {
        let err = import(&ImportSpec {
            name: "x".into(),
            private_key: "  ".into(),
            public_key: None,
            passphrase: None,
        })
        .unwrap_err();
        assert_eq!(err, "Paste the private key");
    }
}
