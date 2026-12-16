//! `ssh:*`: connecting (with secrets filled in from the vault), the
//! terminal channel, prompts and port forwards.

use serde_json::{Map, Value, json};
use ssh_core::{ConnectConfig, ForwardSpec};
use tauri::State;
use vault::Vault;

use crate::state::{AppState, error_reply, with_vault};

fn text(map: &Map<String, Value>, field: &str) -> Option<String> {
    map.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn secret(map: &Map<String, Value>, field: &str) -> Option<Value> {
    text(map, field).map(Value::String)
}

/// The connect request with saved-host fields and Keychain keys filled in,
/// exactly as the `ssh:connect` handler in main.js merged them.
pub fn resolve_connect(config: &Value, vault: &Vault) -> Result<Map<String, Value>, String> {
    let request = config.as_object().cloned().unwrap_or_default();
    let mut full = request.clone();

    if let Some(host_id) = text(&request, "hostId") {
        let saved = vault
            .get_host_secret(&host_id)
            .map_err(|err| err.to_string())?
            .ok_or("Saved host not found")?;
        full.extend(saved);
        for field in ["cols", "rows", "mode"] {
            match request.get(field) {
                Some(value) => full.insert(field.into(), value.clone()),
                None => full.remove(field),
            };
        }
        if let Some(password) = secret(&request, "password") {
            full.insert("password".into(), password);
        }
    }

    if let Some(key_id) = text(&full, "keyId") {
        let key = vault
            .get_key_secret(&key_id)
            .map_err(|err| err.to_string())?
            .ok_or("Key not found in Keychain")?;
        full.insert(
            "privateKey".into(),
            key.get("private").cloned().unwrap_or(Value::Null),
        );
        full.insert(
            "publicKey".into(),
            key.get("public").cloned().unwrap_or(Value::Null),
        );
        if let Some(passphrase) = secret(&key, "passphrase") {
            full.insert("passphrase".into(), passphrase);
        }
    }

    if let Some(install_id) = text(&request, "installKeyId") {
        let key = vault
            .get_key_secret(&install_id)
            .map_err(|err| err.to_string())?
            .ok_or("Key to install was not found in the Keychain")?;
        full.insert(
            "publicKey".into(),
            key.get("public").cloned().unwrap_or(Value::Null),
        );
        full.insert("mode".into(), json!("keycopy"));
    }
    Ok(full)
}

/// Turns the merged request into ssh-core's typed config. JavaScript let
/// empty strings stand for "not set" and accepted `"22"` as a port.
pub fn to_connect_config(mut full: Map<String, Value>) -> Result<ConnectConfig, String> {
    full.retain(|_, value| !value.is_null() && value.as_str() != Some(""));
    if let Some(Value::String(port)) = full.get("port") {
        let parsed = port.trim().parse::<u16>().map_err(|_| "Invalid port")?;
        full.insert("port".into(), json!(parsed));
    }
    serde_json::from_value(Value::Object(full)).map_err(|err| format!("Invalid connection: {err}"))
}

#[tauri::command]
pub async fn ssh_connect(state: State<'_, AppState>, config: Value) -> Result<Value, String> {
    let resolved = with_vault(&state.vault, move |vault| resolve_connect(&config, vault)).await?;
    let connect = match resolved.and_then(to_connect_config) {
        Ok(connect) => connect,
        Err(err) => return Ok(error_reply(err)),
    };
    Ok(match state.ssh.connect(&connect) {
        Ok(session_id) => json!({ "sessionId": session_id }),
        Err(err) => error_reply(err),
    })
}

#[tauri::command]
pub fn ssh_host_key_response(state: State<'_, AppState>, session_id: String, trust: Option<Value>) {
    // `Boolean(trust)`.
    let trust = match trust {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => flag,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    };
    state.prompts.answer_host_key(&session_id, trust);
}

#[tauri::command]
pub fn ssh_password_response(
    state: State<'_, AppState>,
    session_id: String,
    password: Option<String>,
) {
    let password = password.filter(|p| !p.is_empty());
    state.prompts.answer_password(&session_id, password);
}

#[tauri::command]
pub async fn ssh_write(
    state: State<'_, AppState>,
    session_id: String,
    data: String,
) -> Result<(), String> {
    state.ssh.write(&session_id, data.as_bytes()).await;
    Ok(())
}

#[tauri::command]
pub async fn ssh_resize(
    state: State<'_, AppState>,
    session_id: String,
    cols: u32,
    rows: u32,
) -> Result<(), String> {
    state.share.publish_size(&session_id, cols, rows);
    state.ssh.resize(&session_id, cols, rows).await;
    Ok(())
}

#[tauri::command]
pub async fn ssh_disconnect(state: State<'_, AppState>, session_id: String) -> Result<(), String> {
    state.prompts.settle(&session_id);
    state.ssh.disconnect(&session_id).await;
    Ok(())
}

#[tauri::command]
pub fn ssh_attach(state: State<'_, AppState>, session_id: String) -> ssh_core::Attach {
    state.ssh.attach(&session_id)
}

#[tauri::command]
pub async fn ssh_forward_start(
    state: State<'_, AppState>,
    session_id: String,
    spec: ForwardSpec,
) -> Result<Value, String> {
    Ok(match state.ssh.start_forward(&session_id, &spec).await {
        Ok(forward) => json!({ "forward": forward }),
        Err(err) => error_reply(err),
    })
}

#[tauri::command]
pub fn ssh_forward_stop(
    state: State<'_, AppState>,
    session_id: String,
    forward_id: String,
) -> Value {
    json!({ "ok": state.ssh.stop_forward(&session_id, &forward_id) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vault::NewKey;

    fn vault_with_host_and_key() -> (Vault, String, String) {
        let mut vault = Vault::open_in_memory().unwrap();
        vault.setup("correct horse battery").unwrap();
        let keys = vault
            .save_key(&NewKey {
                name: "demo".into(),
                key_type: "ed25519".into(),
                private: "PRIVATE".into(),
                public: "ssh-ed25519 AAAA demo".into(),
                passphrase: Some("kp".into()),
                fingerprint: "SHA256:x".into(),
                ..NewKey::default()
            })
            .unwrap();
        let key_id = keys[0]["id"].as_str().unwrap().to_owned();
        let hosts = vault
            .save_host(&json!({
                "host": "example.com", "port": 2222, "username": "demo",
                "password": "saved-pw", "keyId": key_id, "icon": "apple",
            }))
            .unwrap();
        let host_id = hosts[0]["id"].as_str().unwrap().to_owned();
        (vault, host_id, key_id)
    }

    #[test]
    fn saved_hosts_bring_their_secrets_and_key() {
        let (vault, host_id, _) = vault_with_host_and_key();
        let full = resolve_connect(
            &json!({ "hostId": host_id, "cols": 100, "rows": 30 }),
            &vault,
        )
        .unwrap();
        assert_eq!(full["host"], json!("example.com"));
        assert_eq!(full["password"], json!("saved-pw"));
        assert_eq!(full["privateKey"], json!("PRIVATE"));
        assert_eq!(full["passphrase"], json!("kp"));
        assert_eq!(full["id"], json!(host_id));
        assert_eq!(full["cols"], json!(100));
        assert!(full.get("mode").is_none());

        let config = to_connect_config(full).unwrap();
        assert_eq!(config.port, Some(2222));
        assert_eq!(config.id.as_deref(), Some(host_id.as_str()));
        assert_eq!(config.icon.as_deref(), Some("apple"));
    }

    #[test]
    fn a_typed_password_beats_the_saved_one() {
        let (vault, host_id, _) = vault_with_host_and_key();
        let full =
            resolve_connect(&json!({ "hostId": host_id, "password": "typed" }), &vault).unwrap();
        assert_eq!(full["password"], json!("typed"));
    }

    #[test]
    fn installing_a_key_switches_to_keycopy() {
        let (vault, host_id, key_id) = vault_with_host_and_key();
        let full = resolve_connect(
            &json!({ "hostId": host_id, "installKeyId": key_id, "mode": "shell" }),
            &vault,
        )
        .unwrap();
        assert_eq!(full["mode"], json!("keycopy"));
        assert_eq!(full["publicKey"], json!("ssh-ed25519 AAAA demo"));
        assert_eq!(
            to_connect_config(full).unwrap().mode,
            ssh_core::Mode::Keycopy
        );
    }

    #[test]
    fn missing_records_report_the_electron_messages() {
        let (vault, _, _) = vault_with_host_and_key();
        assert_eq!(
            resolve_connect(&json!({ "hostId": "nope" }), &vault).unwrap_err(),
            "Saved host not found"
        );
        assert_eq!(
            resolve_connect(&json!({ "host": "h", "keyId": "nope" }), &vault).unwrap_err(),
            "Key not found in Keychain"
        );
        assert_eq!(
            resolve_connect(&json!({ "host": "h", "installKeyId": "nope" }), &vault).unwrap_err(),
            "Key to install was not found in the Keychain"
        );
    }

    #[test]
    fn ad_hoc_requests_accept_string_ports_and_blank_fields() {
        let config = to_connect_config(
            json!({ "host": "example.com", "port": "22", "username": "demo",
                    "privateKeyPath": "", "password": "pw", "mode": "" })
            .as_object()
            .cloned()
            .unwrap(),
        )
        .unwrap();
        assert_eq!(config.port, Some(22));
        assert!(config.private_key_path.is_none());
        assert_eq!(config.mode, ssh_core::Mode::Shell);
        assert!(to_connect_config(json!({ "port": "x" }).as_object().cloned().unwrap()).is_err());
    }

    #[test]
    fn locked_vault_refuses_saved_hosts() {
        let (mut vault, host_id, _) = vault_with_host_and_key();
        vault.lock();
        assert_eq!(
            resolve_connect(&json!({ "hostId": host_id }), &vault).unwrap_err(),
            "Vault is locked"
        );
    }
}
