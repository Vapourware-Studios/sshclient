//! Base64 the way Node's `Buffer.from(s, 'base64')` reads it: characters
//! outside the alphabet are skipped, padding is optional, and the URL-safe
//! alphabet is accepted too.

use base64::Engine;
use base64::engine::DecodePaddingMode;
#[cfg(test)]
use base64::engine::general_purpose::STANDARD;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};

const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::RequireNone)
        .with_decode_allow_trailing_bits(true),
);

pub fn decode_lenient(s: &str) -> Vec<u8> {
    let mut cleaned: String = s
        .chars()
        .take_while(|&c| c != '=')
        .filter_map(|c| match c {
            '-' => Some('+'),
            '_' => Some('/'),
            c if c.is_ascii_alphanumeric() || c == '+' || c == '/' => Some(c),
            _ => None,
        })
        .collect();
    // A single dangling character carries no whole byte.
    if cleaned.len() % 4 == 1 {
        cleaned.pop();
    }
    LENIENT.decode(cleaned).unwrap_or_default()
}

#[cfg(test)]
pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_node_reads() {
        assert_eq!(decode_lenient("aGVsbG8="), b"hello");
        assert_eq!(decode_lenient("aGVsbG8"), b"hello");
        assert_eq!(decode_lenient("  aGVs\nbG8=\n"), b"hello");
        assert_eq!(decode_lenient("-_8="), vec![0xfb, 0xff]);
        assert_eq!(decode_lenient(""), Vec::<u8>::new());
    }
}
