//! Algorithms offered to the server.
//!
//! russh's own defaults are narrower than ssh2's (no ECDH-NIST kex, no
//! aes128-gcm, no SHA-1 MACs). The Electron build offered ssh2's defaults, so
//! pinning that list here keeps every server it could reach reachable.

use std::borrow::Cow;

use russh::keys::{Algorithm, EcdsaCurve, HashAlg};
use russh::{Preferred, cipher, compression, kex, mac};

const KEX: &[kex::Name] = &[
    kex::CURVE25519_PRE_RFC_8731,
    kex::CURVE25519,
    kex::ECDH_SHA2_NISTP256,
    kex::ECDH_SHA2_NISTP384,
    kex::ECDH_SHA2_NISTP521,
    kex::DH_GEX_SHA256,
    kex::DH_G14_SHA256,
    kex::DH_G15_SHA512,
    kex::DH_G16_SHA512,
    kex::DH_G17_SHA512,
    kex::DH_G18_SHA512,
    // Not algorithms: russh signals ext-info and strict-kex this way.
    kex::EXTENSION_SUPPORT_AS_CLIENT,
    kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
];

const HOST_KEYS: &[Algorithm] = &[
    Algorithm::Ed25519,
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    },
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP384,
    },
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP521,
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha512),
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha256),
    },
    Algorithm::Rsa { hash: None },
];

const CIPHERS: &[cipher::Name] = &[
    cipher::AES_128_GCM,
    cipher::AES_256_GCM,
    cipher::AES_128_CTR,
    cipher::AES_192_CTR,
    cipher::AES_256_CTR,
    cipher::CHACHA20_POLY1305,
];

const MACS: &[mac::Name] = &[
    mac::HMAC_SHA256_ETM,
    mac::HMAC_SHA512_ETM,
    mac::HMAC_SHA1_ETM,
    mac::HMAC_SHA256,
    mac::HMAC_SHA512,
    mac::HMAC_SHA1,
];

const NO_COMPRESSION: &[compression::Name] = &[compression::NONE];
const WITH_COMPRESSION: &[compression::Name] = &[
    compression::ZLIB_LEGACY,
    compression::ZLIB,
    compression::NONE,
];

pub fn preferred(compress: bool) -> Preferred {
    Preferred {
        kex: Cow::Borrowed(KEX),
        key: Cow::Borrowed(HOST_KEYS),
        cipher: Cow::Borrowed(CIPHERS),
        mac: Cow::Borrowed(MACS),
        compression: Cow::Borrowed(if compress {
            WITH_COMPRESSION
        } else {
            NO_COMPRESSION
        }),
        ..Preferred::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_everything_ssh2_offered_by_default() {
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let p = preferred(false);
        let kex: Vec<String> = p.kex.iter().map(|k| k.as_ref().to_string()).collect();
        for want in names(&[
            "curve25519-sha256",
            "curve25519-sha256@libssh.org",
            "ecdh-sha2-nistp256",
            "ecdh-sha2-nistp384",
            "ecdh-sha2-nistp521",
            "diffie-hellman-group-exchange-sha256",
            "diffie-hellman-group14-sha256",
            "diffie-hellman-group16-sha512",
            "diffie-hellman-group18-sha512",
        ]) {
            assert!(kex.contains(&want), "{want}");
        }
        let ciphers: Vec<String> = p.cipher.iter().map(|c| c.as_ref().to_string()).collect();
        assert!(ciphers.contains(&"aes128-gcm@openssh.com".to_string()));
        let macs: Vec<String> = p.mac.iter().map(|m| m.as_ref().to_string()).collect();
        assert!(macs.contains(&"hmac-sha1".to_string()));
    }

    #[test]
    fn compression_is_only_offered_when_asked_for() {
        assert_eq!(preferred(false).compression.len(), 1);
        assert!(preferred(true).compression.len() > 1);
    }
}
