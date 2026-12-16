//! What happens to terminal output on its way to the UI: UTF-8 reassembly
//! across packet boundaries, the scrollback kept for re-attaching, the session
//! recording, and the log lines shown while no terminal is attached yet.

use std::collections::VecDeque;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

pub const MAX_HISTORY_CHARS: usize = 200_000;
pub const MAX_RECORDING_CHARS: usize = 2_000_000;

/// Decodes a byte stream as UTF-8 when a character may be split across two
/// packets. Invalid bytes become U+FFFD, like Node's `StringDecoder`.
#[derive(Debug, Default)]
pub struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    pub fn decode(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(chunk);
        let mut out = String::with_capacity(bytes.len());
        let mut rest = bytes.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    out.push_str(valid);
                    return out;
                }
                Err(e) => {
                    let (valid, after) = rest.split_at(e.valid_up_to());
                    out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                    match e.error_len() {
                        Some(bad) => {
                            out.push('\u{FFFD}');
                            rest = &after[bad..];
                        }
                        None => {
                            // Incomplete sequence at the end: wait for the rest.
                            self.pending = after.to_vec();
                            return out;
                        }
                    }
                }
            }
        }
    }

    /// Whatever is left when the stream ends can never complete.
    pub fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            String::new()
        } else {
            self.pending.clear();
            "\u{FFFD}".into()
        }
    }
}

static OSC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").unwrap());
static CSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap());
static ESC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b[@-_]").unwrap());
static CTRL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\x00-\x08\x0b-\x1f\x7f]").unwrap());

pub fn strip_control_sequences(text: &str) -> String {
    let text = OSC.replace_all(text, "");
    let text = CSI.replace_all(&text, "");
    let text = ESC.replace_all(&text, "");
    CTRL.replace_all(&text, "").into_owned()
}

#[derive(Debug, Clone, Serialize)]
pub struct Frame {
    /// Milliseconds since the session started.
    pub at: u64,
    pub data: String,
}

/// Keeps the newest output, dropping whole chunks from the front once over
/// `limit` characters, but never the last one.
#[derive(Debug)]
pub struct Bounded<T> {
    items: VecDeque<T>,
    chars: usize,
    limit: usize,
}

pub trait CharLen {
    fn char_len(&self) -> usize;
}
impl CharLen for String {
    fn char_len(&self) -> usize {
        self.chars().count()
    }
}
impl CharLen for Frame {
    fn char_len(&self) -> usize {
        self.data.chars().count()
    }
}

impl<T: CharLen> Bounded<T> {
    pub fn new(limit: usize) -> Self {
        Self {
            items: VecDeque::new(),
            chars: 0,
            limit,
        }
    }

    pub fn push(&mut self, item: T) {
        self.chars += item.char_len();
        self.items.push_back(item);
        while self.items.len() > 1 && self.chars > self.limit {
            if let Some(old) = self.items.pop_front() {
                self.chars -= old.char_len();
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter()
    }

    pub fn into_vec(self) -> Vec<T> {
        self.items.into()
    }
}

/// Turns raw output into clean, whole log lines.
#[derive(Debug, Default)]
pub struct LineLogger {
    buffer: String,
}

impl LineLogger {
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.buffer.push_str(text);
        let Some(last_newline) = self.buffer.rfind('\n') else {
            return Vec::new();
        };
        let complete: String = self.buffer.drain(..=last_newline).collect();
        complete
            .split('\n')
            .map(|line| {
                strip_control_sequences(line.strip_suffix('\r').unwrap_or(line))
                    .trim()
                    .to_string()
            })
            .filter(|line| !line.is_empty())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_reassembles_characters_split_across_chunks() {
        let mut d = Utf8Decoder::default();
        let bytes = "héllo ✓".as_bytes();
        let split = bytes.len() - 2; // inside the 3-byte check mark
        let first = d.decode(&bytes[..split]);
        let second = d.decode(&bytes[split..]);
        assert_eq!(format!("{first}{second}"), "héllo ✓");
        assert_eq!(d.finish(), "");
    }

    #[test]
    fn decoder_replaces_invalid_bytes_and_keeps_going() {
        let mut d = Utf8Decoder::default();
        assert_eq!(d.decode(b"a\xffb"), "a\u{FFFD}b");
        assert_eq!(d.decode(b"\xe2\x9c"), "");
        assert_eq!(d.finish(), "\u{FFFD}");
    }

    #[test]
    fn strips_colour_title_and_control_sequences() {
        let raw = "\x1b]0;title\x07\x1b[1;32mgreen\x1b[0m\x1bMbell\x07";
        assert_eq!(strip_control_sequences(raw), "greenbell");
    }

    #[test]
    fn bounded_drops_oldest_but_never_the_last_chunk() {
        let mut b = Bounded::new(5);
        b.push("abc".to_string());
        b.push("def".to_string());
        assert_eq!(b.iter().cloned().collect::<Vec<_>>(), ["def"]);
        b.push("0123456789".to_string());
        assert_eq!(b.iter().cloned().collect::<Vec<_>>(), ["0123456789"]);
    }

    #[test]
    fn line_logger_emits_only_complete_clean_lines() {
        let mut l = LineLogger::default();
        assert!(l.push("Welcome to \x1b[1mbox").is_empty());
        assert_eq!(
            l.push("\r\n\r\n  last login\r\npartial"),
            ["Welcome to box", "last login"]
        );
        assert_eq!(l.push(" line\n"), ["partial line"]);
    }
}
