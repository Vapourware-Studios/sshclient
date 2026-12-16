//! Record encryption for the sync server, as in sync.js: AES-256-GCM under
//! the account's data key, with `type:id` as associated data so a record
//! cannot be replayed under another id.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::canonical::canonical;

pub const DEK_LEN: usize = 32;
const IV_LEN: usize = 12;
const TAG_LEN: usize = 16;

pub type Dek = Zeroizing<[u8; DEK_LEN]>;

/// The wire fields of an encrypted record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ciphertext {
    pub iv: String,
    pub auth_tag: String,
    pub ciphertext: String,
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|err| err.to_string())?;
    Ok(bytes)
}

pub fn decode_dek(encoded: &str) -> Result<Dek, String> {
    let bytes = Zeroizing::new(
        B64.decode(encoded)
            .map_err(|_| "Sync key is malformed".to_owned())?,
    );
    let mut dek = Zeroizing::new([0u8; DEK_LEN]);
    if bytes.len() != DEK_LEN {
        return Err("Sync key is malformed".into());
    }
    dek.copy_from_slice(&bytes);
    Ok(dek)
}

fn cipher(dek: &Dek) -> Aes256Gcm {
    Aes256Gcm::new(dek.as_ref().into())
}

fn aad(kind: &str, id: &str) -> Vec<u8> {
    format!("{kind}:{id}").into_bytes()
}

/// Seals `payload`; also returns the ciphertext's length in bytes, which is
/// what the server's size limit counts.
pub fn encrypt_record(
    dek: &Dek,
    kind: &str,
    id: &str,
    payload: &Value,
) -> Result<(Ciphertext, usize), String> {
    let iv: [u8; IV_LEN] = random_bytes()?;
    let plaintext = Zeroizing::new(canonical(payload).into_bytes());
    let mut body = cipher(dek)
        .encrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: &plaintext,
                aad: &aad(kind, id),
            },
        )
        .map_err(|_| "encryption failed".to_owned())?;
    let tag = body.split_off(body.len() - TAG_LEN);
    let size = body.len();
    Ok((
        Ciphertext {
            iv: B64.encode(iv),
            auth_tag: B64.encode(tag),
            ciphertext: B64.encode(body),
        },
        size,
    ))
}

pub fn decrypt_record(
    dek: &Dek,
    kind: &str,
    id: &str,
    sealed: &Ciphertext,
) -> Result<Value, String> {
    let malformed = || "Unsupported state or unable to authenticate data".to_owned();
    let iv = B64.decode(&sealed.iv).map_err(|_| malformed())?;
    let tag = B64.decode(&sealed.auth_tag).map_err(|_| malformed())?;
    let mut body = B64.decode(&sealed.ciphertext).map_err(|_| malformed())?;
    if iv.len() != IV_LEN || tag.len() != TAG_LEN {
        return Err(malformed());
    }
    body.extend_from_slice(&tag);
    let plaintext = Zeroizing::new(
        cipher(dek)
            .decrypt(
                Nonce::from_slice(&iv),
                Payload {
                    msg: &body,
                    aad: &aad(kind, id),
                },
            )
            .map_err(|_| malformed())?,
    );
    serde_json::from_slice(&plaintext).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dek() -> Dek {
        Zeroizing::new([3u8; DEK_LEN])
    }

    #[test]
    fn records_round_trip_under_their_own_id_only() {
        let payload = json!({ "host": "example.com", "port": 22 });
        let (sealed, size) = encrypt_record(&dek(), "host", "a", &payload).unwrap();
        assert_eq!(size, canonical(&payload).len());
        assert_eq!(
            decrypt_record(&dek(), "host", "a", &sealed).unwrap(),
            payload
        );
        assert!(decrypt_record(&dek(), "host", "b", &sealed).is_err());
        assert!(decrypt_record(&dek(), "key", "a", &sealed).is_err());
    }

    #[test]
    fn dek_must_be_32_bytes() {
        assert!(decode_dek(&B64.encode([1u8; 32])).is_ok());
        assert!(decode_dek(&B64.encode([1u8; 16])).is_err());
        assert!(decode_dek("not base64!").is_err());
    }
}
