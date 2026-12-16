//! Key generation, import and fingerprints. Port of the `keys:generate` and
//! `keys:import` handlers in `src/main/main.js`.
//!
//! Fingerprints and public lines must come out byte-identical to what ssh2
//! produced, because the vault already stores them; the spike probe checked
//! that they do.

use std::sync::LazyLock;

use regex::Regex;
use russh::keys::ssh_key::{LineEnding, PrivateKey, PublicKey};
use russh::keys::{Algorithm, EcdsaCurve, HashAlg};
use serde::Serialize;

use crate::error::{Result, SshError};

const ECDSA_BITS: &[u32] = &[256, 384, 521];
const RSA_BITS: &[u32] = &[2048, 3072, 4096];

static COMMENT_UNSAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\w.@-]").unwrap());

/// Same rule as the JS: anything but word chars, `.`, `@`, `-` becomes `_`.
pub fn sanitize_comment(name: &str) -> String {
    COMMENT_UNSAFE.replace_all(name, "_").into_owned()
}

/// `SHA256:` + unpadded base64 of the public key blob, as `ssh-keygen -l` prints.
pub fn fingerprint(public: &PublicKey) -> String {
    public.fingerprint(HashAlg::Sha256).to_string()
}

/// Hex SHA-256 of the raw host key blob: the string the vault keeps per
/// known host (it is what ssh2 handed `hostVerifier` with `hostHash: 'sha256'`).
pub fn host_key_hash(public: &PublicKey) -> Result<String> {
    use sha2::{Digest, Sha256};
    let blob = public
        .to_bytes()
        .map_err(|e| SshError::Key(e.to_string()))?;
    Ok(hex::encode(Sha256::digest(&blob)))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedKey {
    pub key_type: String,
    pub bits: Option<u32>,
    /// OpenSSH-format private key, unencrypted (the vault encrypts it).
    pub private_key: String,
    pub public_key: String,
    pub fingerprint: String,
}

fn required_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(SshError::invalid("Key name is required"));
    }
    Ok(trimmed.to_string())
}

fn algorithm_for(key_type: &str, bits: Option<u32>) -> Result<(Algorithm, Option<u32>)> {
    let check = |allowed: &[u32]| -> Result<u32> {
        bits.filter(|b| allowed.contains(b)).ok_or_else(|| {
            let shown = bits.map(|b| b.to_string()).unwrap_or_else(|| "none".into());
            SshError::invalid(format!("Unsupported {key_type} key size: {shown}"))
        })
    };
    match key_type {
        "ed25519" => Ok((Algorithm::Ed25519, None)),
        "ecdsa" => {
            let b = check(ECDSA_BITS)?;
            let curve = match b {
                256 => EcdsaCurve::NistP256,
                384 => EcdsaCurve::NistP384,
                _ => EcdsaCurve::NistP521,
            };
            Ok((Algorithm::Ecdsa { curve }, Some(b)))
        }
        "rsa" => Ok((Algorithm::Rsa { hash: None }, Some(check(RSA_BITS)?))),
        other => Err(SshError::invalid(format!("Unsupported key type: {other}"))),
    }
}

pub fn generate_key(name: &str, key_type: &str, bits: Option<u32>) -> Result<GeneratedKey> {
    let name = required_name(name)?;
    let (algorithm, bits) = algorithm_for(key_type, bits)?;
    let mut rng = rand::rng();
    let mut key = match (&algorithm, bits) {
        (Algorithm::Rsa { .. }, Some(size)) => {
            let pair = russh::keys::ssh_key::private::RsaKeypair::random(&mut rng, size as usize)
                .map_err(|e| SshError::Key(e.to_string()))?;
            PrivateKey::from(pair)
        }
        _ => PrivateKey::random(&mut rng, algorithm).map_err(|e| SshError::Key(e.to_string()))?,
    };
    key.set_comment(sanitize_comment(&name));
    let public = key.public_key();
    Ok(GeneratedKey {
        key_type: key_type.to_string(),
        bits,
        private_key: key
            .to_openssh(LineEnding::LF)
            .map_err(|e| SshError::Key(e.to_string()))?
            .to_string(),
        public_key: public
            .to_openssh()
            .map_err(|e| SshError::Key(e.to_string()))?,
        fingerprint: fingerprint(public),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedKey {
    pub key_type: String,
    pub bits: Option<u32>,
    pub public_key: String,
    pub fingerprint: String,
}

/// Validates a pasted private key (and optional public key) for the Keychain.
pub fn import_key(
    name: &str,
    private_key: &str,
    public_key: Option<&str>,
    passphrase: Option<&str>,
) -> Result<ImportedKey> {
    let name = required_name(name)?;
    let material = private_key.trim();
    if material.is_empty() {
        return Err(SshError::invalid("Paste the private key"));
    }
    let passphrase = passphrase.filter(|p| !p.is_empty());
    let key = russh::keys::decode_secret_key(material, passphrase).map_err(|e| {
        if PublicKey::from_openssh(material).is_ok() {
            SshError::invalid("This looks like a public key — paste the private key")
        } else {
            SshError::invalid(format!("Could not read key: {e}"))
        }
    })?;

    let pasted_line = match public_key.map(str::trim).filter(|p| !p.is_empty()) {
        None => None,
        Some(text) => {
            let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let pasted = PublicKey::from_openssh(&normalized)
                .map_err(|e| SshError::invalid(format!("Could not read public key: {e}")))?;
            if pasted.key_data() != key.public_key().key_data() {
                return Err(SshError::invalid(
                    "The public key does not match the private key",
                ));
            }
            Some(normalized)
        }
    };

    let mut public = key.public_key().clone();
    public.set_comment(sanitize_comment(&name));
    let (key_type, bits) = match key.algorithm() {
        Algorithm::Ed25519 => ("ed25519".to_string(), None),
        Algorithm::Rsa { .. } => ("rsa".to_string(), None),
        Algorithm::Ecdsa { curve } => {
            let bits = match curve {
                EcdsaCurve::NistP256 => 256,
                EcdsaCurve::NistP384 => 384,
                EcdsaCurve::NistP521 => 521,
            };
            ("ecdsa".to_string(), Some(bits))
        }
        other => (other.as_str().to_string(), None),
    };
    let public_line = match pasted_line {
        Some(line) => line,
        None => public
            .to_openssh()
            .map_err(|e| SshError::Key(e.to_string()))?,
    };
    Ok(ImportedKey {
        key_type,
        bits,
        public_key: public_line,
        fingerprint: fingerprint(&public),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_every_offered_type_and_size() {
        for (kind, bits) in [
            ("ed25519", None),
            ("ecdsa", Some(256)),
            ("ecdsa", Some(384)),
            ("ecdsa", Some(521)),
            ("rsa", Some(2048)),
        ] {
            let key = generate_key("my laptop", kind, bits).unwrap();
            assert!(
                key.private_key
                    .starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"),
                "{kind}"
            );
            assert!(
                key.public_key.ends_with(" my_laptop"),
                "{kind}: {}",
                key.public_key
            );
            assert!(key.fingerprint.starts_with("SHA256:"));
            assert_eq!(key.bits, bits);
        }
    }

    #[test]
    fn rejects_bad_names_types_and_sizes() {
        assert!(
            generate_key("  ", "ed25519", None)
                .unwrap_err()
                .to_string()
                .contains("name is required")
        );
        assert!(
            generate_key("k", "dsa", None)
                .unwrap_err()
                .to_string()
                .contains("Unsupported key type: dsa")
        );
        assert!(
            generate_key("k", "rsa", Some(1024))
                .unwrap_err()
                .to_string()
                .contains("Unsupported rsa key size: 1024")
        );
        assert!(generate_key("k", "ecdsa", None).is_err());
    }

    #[test]
    fn generated_keys_import_back_with_the_same_fingerprint() {
        let made = generate_key("round trip", "ecdsa", Some(384)).unwrap();
        let imported = import_key(
            "round trip",
            &made.private_key,
            Some(&made.public_key),
            None,
        )
        .unwrap();
        assert_eq!(imported.fingerprint, made.fingerprint);
        assert_eq!(imported.key_type, "ecdsa");
        assert_eq!(imported.bits, Some(384));
        assert_eq!(imported.public_key, made.public_key);
    }

    #[test]
    fn import_spots_a_pasted_public_key_and_a_mismatched_pair() {
        let a = generate_key("a", "ed25519", None).unwrap();
        let b = generate_key("b", "ed25519", None).unwrap();
        let err = import_key("a", &a.public_key, None, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("looks like a public key"), "{err}");
        let err = import_key("a", &a.private_key, Some(&b.public_key), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not match"), "{err}");
        let err = import_key("a", "garbage", None, None)
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("Could not read key:"), "{err}");
    }

    #[test]
    fn import_builds_the_public_line_from_the_key_name() {
        let made = generate_key("x", "ed25519", None).unwrap();
        let imported = import_key("work key!", &made.private_key, None, None).unwrap();
        assert!(imported.public_key.starts_with("ssh-ed25519 "));
        assert!(imported.public_key.ends_with(" work_key_"));
    }

    #[test]
    fn sanitizes_comments_like_the_js_did() {
        assert_eq!(sanitize_comment("me@box.local-1"), "me@box.local-1");
        assert_eq!(sanitize_comment("my key/2"), "my_key_2");
    }
}
