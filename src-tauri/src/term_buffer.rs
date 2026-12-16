//! Scrollback for a terminal that may not be on screen yet: output is kept
//! (bounded) and numbered, and only streamed once the tab attaches.

use ssh_core::output::{Bounded, MAX_HISTORY_CHARS, Utf8Decoder};

pub struct TermBuffer {
    decoder: Utf8Decoder,
    history: Bounded<String>,
    seq: u64,
    attached: bool,
}

impl Default for TermBuffer {
    fn default() -> Self {
        Self {
            decoder: Utf8Decoder::default(),
            history: Bounded::new(MAX_HISTORY_CHARS),
            seq: 0,
            attached: false,
        }
    }
}

impl TermBuffer {
    /// Records a chunk of raw output. Returns the text and its sequence
    /// number when it should be streamed to an attached terminal.
    pub fn push(&mut self, bytes: &[u8]) -> Option<(String, u64)> {
        let text = self.decoder.decode(bytes);
        if text.is_empty() {
            return None;
        }
        self.seq += 1;
        self.history.push(text.clone());
        self.attached.then_some((text, self.seq))
    }

    /// Marks the terminal as shown; returns the backlog and last sequence.
    pub fn attach(&mut self) -> (String, u64) {
        self.attached = true;
        (self.history.iter().map(String::as_str).collect(), self.seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_before_attach_is_kept_not_streamed() {
        let mut buffer = TermBuffer::default();
        assert_eq!(buffer.push(b"hello "), None);
        assert_eq!(buffer.attach(), ("hello ".into(), 1));
        assert_eq!(buffer.push(b"world"), Some(("world".into(), 2)));
    }

    #[test]
    fn split_utf8_waits_for_the_rest_of_the_character() {
        let mut buffer = TermBuffer::default();
        buffer.attach();
        let euro = "€".as_bytes();
        assert_eq!(buffer.push(&euro[..1]), None);
        assert_eq!(buffer.push(&euro[1..]), Some(("€".into(), 1)));
    }
}
