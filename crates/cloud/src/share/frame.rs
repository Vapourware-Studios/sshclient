//! The wire format for a shared terminal, ported from shareFrame.js, and the
//! only place its ciphertext is made or opened.
//!
//! A frame is a 24-byte cleartext header followed by AES-256-GCM ciphertext:
//!
//! ```text
//! 0        protocol version
//! 1        frame type
//! 2..3     sender member id (u16 BE)
//! 4..11    sender sequence number (u64 BE)
//! 12..23   iv (12 bytes)
//! 24..     ciphertext || auth tag
//! ```
//!
//! Bytes 0..11 plus the share id are the GCM associated data, which pins a
//! frame to one share, sender, type and position: moved to another share,
//! relabelled or replayed, it stops opening.

use std::collections::HashMap;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use zeroize::Zeroizing;

use crate::record::random_bytes;

pub const PROTOCOL_VERSION: u8 = 1;
pub const HEADER_BYTES: usize = 24;
const IV_START: usize = 12;
const TAG_BYTES: usize = 16;
pub const KEY_BYTES: usize = 32;

/// Comfortably under the relay's 64 KiB ceiling.
pub const MAX_CHUNK_BYTES: usize = 32 * 1024;

pub type ShareKey = Zeroizing<[u8; KEY_BYTES]>;

/// Terminal output, owner to every viewer.
pub const OUTPUT: u8 = 1;
/// The owner's cols x rows, owner to every viewer.
pub const SIZE: u8 = 2;
/// Keystrokes, the viewer holding the keyboard to the owner.
pub const INPUT: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub kind: u8,
    pub member_id: u16,
    pub seq: u64,
    pub plaintext: Vec<u8>,
}

fn aad(header: &[u8], share_id: &[u8]) -> Vec<u8> {
    let mut aad = header[..IV_START].to_vec();
    aad.extend_from_slice(share_id);
    aad
}

/// Seals one frame. `seq` must never repeat for a sender.
pub fn seal(
    key: &ShareKey,
    share_id: &[u8],
    member_id: u16,
    seq: u64,
    kind: u8,
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    let iv: [u8; 12] = random_bytes()?;
    let mut header = Vec::with_capacity(HEADER_BYTES);
    header.push(PROTOCOL_VERSION);
    header.push(kind);
    header.extend_from_slice(&member_id.to_be_bytes());
    header.extend_from_slice(&seq.to_be_bytes());
    header.extend_from_slice(&iv);

    let body = Aes256Gcm::new(key.as_ref().into())
        .encrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: plaintext,
                aad: &aad(&header, share_id),
            },
        )
        .map_err(|_| "share frame: encryption failed".to_owned())?;
    header.extend_from_slice(&body);
    Ok(header)
}

/// Opens a frame, or `None` for anything that fails to authenticate: wrong
/// key or share, a tampered header, an unknown type, or a sequence number
/// that does not advance (frames arrive in order, so that is a replay).
pub fn open(
    key: &ShareKey,
    share_id: &[u8],
    seen: &mut HashMap<u16, u64>,
    frame: &[u8],
) -> Option<Opened> {
    if frame.len() <= HEADER_BYTES + TAG_BYTES {
        return None;
    }
    let header = &frame[..HEADER_BYTES];
    if header[0] != PROTOCOL_VERSION {
        return None;
    }
    let kind = header[1];
    if !(OUTPUT..=INPUT).contains(&kind) {
        return None;
    }
    let member_id = u16::from_be_bytes([header[2], header[3]]);
    let seq = u64::from_be_bytes(header[4..12].try_into().ok()?);
    if seen.get(&member_id).is_some_and(|last| seq <= *last) {
        return None;
    }
    let plaintext = Aes256Gcm::new(key.as_ref().into())
        .decrypt(
            Nonce::from_slice(&header[IV_START..HEADER_BYTES]),
            Payload {
                msg: &frame[HEADER_BYTES..],
                aad: &aad(header, share_id),
            },
        )
        .ok()?;
    seen.insert(member_id, seq);
    Some(Opened {
        kind,
        member_id,
        seq,
        plaintext,
    })
}

/// Splits a payload so no frame exceeds the relay's ceiling.
pub fn chunk(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return vec![bytes];
    }
    bytes.chunks(MAX_CHUNK_BYTES).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> ShareKey {
        Zeroizing::new([byte; KEY_BYTES])
    }

    const SHARE: &[u8] = b"shr_aaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn frames_open_once_in_order() {
        let mut seen = HashMap::new();
        let first = seal(&key(1), SHARE, 0, 0, OUTPUT, b"hello").unwrap();
        let second = seal(&key(1), SHARE, 0, 1, OUTPUT, b"world").unwrap();
        let opened = open(&key(1), SHARE, &mut seen, &first).unwrap();
        assert_eq!(opened.plaintext, b"hello");
        assert_eq!((opened.kind, opened.member_id, opened.seq), (OUTPUT, 0, 0));
        assert!(open(&key(1), SHARE, &mut seen, &first).is_none(), "replay");
        assert!(open(&key(1), SHARE, &mut seen, &second).is_some());
    }

    #[test]
    fn frames_are_bound_to_key_share_and_header() {
        let frame = seal(&key(1), SHARE, 3, 7, INPUT, b"ls\r").unwrap();
        let fresh = || HashMap::new();
        assert!(open(&key(2), SHARE, &mut fresh(), &frame).is_none());
        assert!(open(&key(1), b"shr_other", &mut fresh(), &frame).is_none());
        let mut relabelled = frame.clone();
        relabelled[1] = OUTPUT;
        assert!(open(&key(1), SHARE, &mut fresh(), &relabelled).is_none());
        let mut unknown = frame.clone();
        unknown[1] = 9;
        assert!(open(&key(1), SHARE, &mut fresh(), &unknown).is_none());
        assert!(open(&key(1), SHARE, &mut fresh(), &frame[..30]).is_none());
    }

    #[test]
    fn big_payloads_are_chunked() {
        let data = vec![b'x'; MAX_CHUNK_BYTES * 2 + 1];
        let parts = chunk(&data);
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.len() <= MAX_CHUNK_BYTES));
    }
}
