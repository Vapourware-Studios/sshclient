//! Key derivation and record sealing, byte-compatible with vault.js:
//! scrypt (N = 2^17, r = 8, p = 1) to a 32-byte key, then AES-256-GCM over
//! the record's JSON with a random 12-byte IV. IV, tag and ciphertext are
//! stored as separate standard base64 strings.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::error::{Result, VaultError};

pub const KEY_LEN: usize = 32;
pub const SALT_LEN: usize = 16;
const IV_LEN: usize = 12;
const TAG_LEN: usize = 16;
const SCRYPT_LOG_N: u8 = 17;
const SCRYPT_R: u32 = 8;
const SCRYPT_P: u32 = 1;

/// The vault key. Wiped from memory when dropped.
pub type Key = Zeroizing<[u8; KEY_LEN]>;

/// One encrypted record, in the field names vault.js stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sealed {
    pub iv: String,
    pub auth_tag: String,
    pub ciphertext: String,
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|err| VaultError::Crypto(err.to_string()))?;
    Ok(bytes)
}

pub fn derive_key(password: &str, salt: &[u8]) -> Result<Key> {
    let params = scrypt::Params::new(SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P, KEY_LEN)
        .map_err(|err| VaultError::Crypto(err.to_string()))?;
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    scrypt::scrypt(password.as_bytes(), salt, &params, key.as_mut())
        .map_err(|err| VaultError::Crypto(err.to_string()))?;
    Ok(key)
}

fn cipher(key: &Key) -> Result<Aes256Gcm> {
    Aes256Gcm::new_from_slice(key.as_ref()).map_err(|err| VaultError::Crypto(err.to_string()))
}

pub fn seal(key: &Key, value: &Value) -> Result<Sealed> {
    let iv: [u8; IV_LEN] = random_bytes()?;
    let plaintext = Zeroizing::new(serde_json::to_vec(value)?);
    let mut body = cipher(key)?
        .encrypt(Nonce::from_slice(&iv), plaintext.as_slice())
        .map_err(|_| VaultError::Crypto("encryption failed".into()))?;
    let tag = body.split_off(body.len() - TAG_LEN);
    Ok(Sealed {
        iv: B64.encode(iv),
        auth_tag: B64.encode(tag),
        ciphertext: B64.encode(body),
    })
}

pub fn open(key: &Key, sealed: &Sealed) -> Result<Value> {
    let malformed = || VaultError::Crypto("malformed record".into());
    let iv = B64.decode(&sealed.iv).map_err(|_| malformed())?;
    let tag = B64.decode(&sealed.auth_tag).map_err(|_| malformed())?;
    let mut body = B64.decode(&sealed.ciphertext).map_err(|_| malformed())?;
    if iv.len() != IV_LEN || tag.len() != TAG_LEN {
        return Err(malformed());
    }
    body.extend_from_slice(&tag);
    let plaintext = Zeroizing::new(
        cipher(key)?
            .decrypt(Nonce::from_slice(&iv), body.as_slice())
            .map_err(|_| {
                VaultError::Crypto("Unsupported state or unable to authenticate data".into())
            })?,
    );
    Ok(serde_json::from_slice(&plaintext)?)
}

pub fn encode_salt(salt: &[u8]) -> String {
    B64.encode(salt)
}

pub fn decode_salt(salt: &str) -> Result<Vec<u8>> {
    B64.decode(salt)
        .map_err(|_| VaultError::Crypto("malformed salt".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NODE_SCRYPT_VECTOR: &str = include_str!("../tests/fixtures/scrypt_vector.txt");

    fn test_key() -> Key {
        Zeroizing::new([7u8; KEY_LEN])
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sealed_records_round_trip() {
        let key = test_key();
        let value = json!({ "host": "example.com", "port": 22 });
        let sealed = seal(&key, &value).unwrap();
        assert_eq!(open(&key, &sealed).unwrap(), value);
    }

    #[test]
    fn every_seal_uses_a_fresh_iv() {
        let key = test_key();
        let value = json!({ "a": 1 });
        assert_ne!(
            seal(&key, &value).unwrap().iv,
            seal(&key, &value).unwrap().iv
        );
    }

    #[test]
    fn wrong_key_is_refused() {
        let sealed = seal(&test_key(), &json!({ "a": 1 })).unwrap();
        let other = Zeroizing::new([8u8; KEY_LEN]);
        assert!(open(&other, &sealed).is_err());
    }

    #[test]
    fn tampered_ciphertext_is_refused() {
        let key = test_key();
        let mut sealed = seal(&key, &json!({ "a": 1 })).unwrap();
        let mut body = B64.decode(&sealed.ciphertext).unwrap();
        body[0] ^= 1;
        sealed.ciphertext = B64.encode(body);
        assert!(open(&key, &sealed).is_err());
    }

    #[test]
    fn malformed_fields_are_refused() {
        let key = test_key();
        let mut sealed = seal(&key, &json!({ "a": 1 })).unwrap();
        sealed.iv = "AAAA".into();
        assert!(open(&key, &sealed).is_err());
        sealed.iv = "not base64!".into();
        assert!(open(&key, &sealed).is_err());
    }

    /// The fixture is Node's `crypto.scryptSync('correct horse',
    /// Buffer.alloc(16, 1), 32, { N: 2 ** 17, r: 8, p: 1 })` in hex.
    #[test]
    fn scrypt_matches_node() {
        let key = derive_key("correct horse", &[1u8; SALT_LEN]).unwrap();
        assert_eq!(hex(key.as_ref()), NODE_SCRYPT_VECTOR.trim());
    }
}
