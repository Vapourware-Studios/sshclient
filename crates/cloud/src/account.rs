//! The linked account as stored in the vault (`sync.account`), the server
//! URLs, and the small helpers sign-in needs.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use vault::Vault;

pub const ACCOUNT_META: &str = "sync.account";
pub const LAST_VERSION_META: &str = "sync.lastVersion";
const API_URL_META: &str = "sync.apiUrl";
const CONNECT_URL_META: &str = "sync.connectUrl";

/// A linked device: its token and the account's data key (base64).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clerk_user_id: Option<Value>,
    pub dek: String,
}

/// The servers used when the vault names none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Urls {
    pub api_url: String,
    pub connect_url: String,
}

/// Every caller appends its own `/path`, so a trailing slash would land
/// them on `//path`.
pub fn trim_url(url: &str) -> String {
    url.trim_end_matches('/').to_owned()
}

pub fn read_account(vault: &Vault) -> Option<Account> {
    if !vault.is_unlocked() {
        return None;
    }
    let value = vault.meta_get_secret(ACCOUNT_META).ok().flatten()?;
    serde_json::from_value(value).ok()
}

fn meta_or(vault: &Vault, key: &str, fallback: &str) -> String {
    let stored = vault.get_meta(key).ok().flatten().filter(|v| !v.is_empty());
    trim_url(stored.as_deref().unwrap_or(fallback))
}

pub fn read_urls(vault: &Vault, defaults: &Urls) -> Urls {
    Urls {
        api_url: meta_or(vault, API_URL_META, &defaults.api_url),
        connect_url: meta_or(vault, CONNECT_URL_META, &defaults.connect_url),
    }
}

pub fn write_urls(vault: &Vault, urls: &Value) -> vault::Result<()> {
    for (field, key) in [("apiUrl", API_URL_META), ("connectUrl", CONNECT_URL_META)] {
        if let Some(url) = urls
            .get(field)
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
        {
            vault.set_meta(key, &trim_url(url))?;
        }
    }
    Ok(())
}

pub fn last_version(vault: &Vault) -> i64 {
    vault
        .get_meta(LAST_VERSION_META)
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map_or(0, |v| v as i64)
}

pub fn base64url(bytes: &[u8]) -> String {
    B64URL.encode(bytes)
}

pub fn base64(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    B64.decode(text).ok()
}

/// The PKCE challenge for a verifier.
pub fn challenge(verifier: &str) -> String {
    base64url(&Sha256::digest(verifier.as_bytes()))
}

/// JavaScript's `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    const KEEP: &[u8] = b"-_.!~*'()";
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || KEEP.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_lose_trailing_slashes() {
        assert_eq!(trim_url("https://example.com//"), "https://example.com");
    }

    #[test]
    fn uri_components_encode_like_javascript() {
        assert_eq!(encode_uri_component("demo's Mac (2)"), "demo's%20Mac%20(2)");
        assert_eq!(encode_uri_component("é/&"), "%C3%A9%2F%26");
    }

    /// RFC 7636 appendix B.
    #[test]
    fn challenge_matches_rfc_7636() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
