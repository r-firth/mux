//! Streaming OSC 52 clipboard sequence scanner for pane PTY output.
//!
//! Detects `ESC ] 52 ; <sel> ; <b64> (BEL | ESC \)`, ignores `?` clipboard
//! queries, caps decoded payloads at 1 MiB, validates UTF-8, and returns
//! clipboard strings ready to broadcast as `ServerEvent::ClipboardSet`.

/// Maximum decoded clipboard payload size (1 MiB).
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;
/// Upper bound on raw base64 bytes accepted before discarding a sequence
/// (4/3 of 1 MiB plus generous headroom for optional whitespace).
const MAX_ENCODED_BYTES: usize = (MAX_CLIPBOARD_BYTES / 3 + 2) * 4 + 4096;
/// Upper bound on selector length (e.g. `c`, `p`, `s`, `cp`).
const MAX_SELECTOR_BYTES: usize = 32;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum State {
    #[default]
    Ground,
    Escape,
    OscCode,
    Selector,
    Payload,
    PayloadEscape,
    Discard,
    DiscardEscape,
}

/// Incremental, chunk-boundary-safe parser for OSC 52 clipboard writes.
#[derive(Debug, Default)]
pub struct Osc52Scanner {
    state: State,
    code: u16,
    code_digits: u8,
    selector_len: usize,
    payload: Vec<u8>,
}

impl Osc52Scanner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk of PTY output bytes and return any completed, valid UTF-8
    /// OSC 52 clipboard payloads discovered in this chunk.
    pub fn scan(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut results = Vec::new();
        for &byte in bytes {
            self.step(byte, &mut results);
        }
        results
    }

    fn reset(&mut self) {
        self.state = State::Ground;
        self.code = 0;
        self.code_digits = 0;
        self.selector_len = 0;
        self.payload.clear();
    }

    fn step(&mut self, byte: u8, results: &mut Vec<String>) {
        match self.state {
            State::Ground => {
                if byte == ESC {
                    self.state = State::Escape;
                }
            }
            State::Escape => {
                if byte == b']' {
                    self.state = State::OscCode;
                    self.code = 0;
                    self.code_digits = 0;
                } else if byte == ESC {
                    self.state = State::Escape;
                } else {
                    self.state = State::Ground;
                }
            }
            State::OscCode => self.step_osc_code(byte),
            State::Selector => self.step_selector(byte),
            State::Payload => self.step_payload(byte, results),
            State::PayloadEscape => {
                if byte == b'\\' {
                    self.finish_payload(results);
                } else if byte == b']' {
                    // Aborted previous OSC and started a fresh OSC immediately.
                    self.reset();
                    self.state = State::OscCode;
                } else if byte == ESC {
                    self.reset();
                    self.state = State::Escape;
                } else {
                    self.reset();
                }
            }
            State::Discard => {
                if byte == BEL {
                    self.reset();
                } else if byte == ESC {
                    self.state = State::DiscardEscape;
                }
            }
            State::DiscardEscape => {
                if byte == b'\\' {
                    self.reset();
                } else if byte == b']' {
                    self.reset();
                    self.state = State::OscCode;
                } else if byte == ESC {
                    self.state = State::DiscardEscape;
                } else {
                    self.state = State::Discard;
                }
            }
        }
    }

    fn step_osc_code(&mut self, byte: u8) {
        match byte {
            b'0'..=b'9' => {
                if self.code_digits < 5 {
                    self.code = self
                        .code
                        .saturating_mul(10)
                        .saturating_add(u16::from(byte - b'0'));
                    self.code_digits += 1;
                } else {
                    self.state = State::Discard;
                }
            }
            b';' if self.code == 52 && self.code_digits > 0 => {
                self.selector_len = 0;
                self.payload.clear();
                self.state = State::Selector;
            }
            BEL => self.reset(),
            ESC => {
                self.reset();
                self.state = State::Escape;
            }
            _ => self.state = State::Discard,
        }
    }

    fn step_selector(&mut self, byte: u8) {
        match byte {
            b';' => {
                self.payload.clear();
                self.state = State::Payload;
            }
            BEL => self.reset(),
            ESC => {
                self.reset();
                self.state = State::Escape;
            }
            _ => {
                self.selector_len += 1;
                if self.selector_len > MAX_SELECTOR_BYTES {
                    self.state = State::Discard;
                }
            }
        }
    }

    fn step_payload(&mut self, byte: u8, results: &mut Vec<String>) {
        match byte {
            BEL => self.finish_payload(results),
            ESC => self.state = State::PayloadEscape,
            _ => {
                if self.payload.len() >= MAX_ENCODED_BYTES {
                    self.payload.clear();
                    self.state = State::Discard;
                } else {
                    self.payload.push(byte);
                }
            }
        }
    }

    fn finish_payload(&mut self, results: &mut Vec<String>) {
        if let Some(decoded) = decode_osc52_payload(&self.payload) {
            results.push(decoded);
        }
        self.reset();
    }
}

fn decode_osc52_payload(raw: &[u8]) -> Option<String> {
    let trimmed: Vec<u8> = raw
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();

    // `?` is a clipboard read query, never a clipboard write.
    if trimmed == b"?" {
        return None;
    }

    if trimmed.is_empty() {
        return Some(String::new());
    }

    // Standard base64 accepts optional missing trailing `=` padding from some
    // terminal apps; pad to a 4-byte multiple unless remainder is 1 (invalid).
    let mut padded = trimmed;
    match padded.len() % 4 {
        0 => {}
        2 => padded.extend_from_slice(b"=="),
        3 => padded.push(b'='),
        _ => return None,
    }

    let b64_str = std::str::from_utf8(&padded).ok()?;
    let decoded = mux_web::crypto::base64_decode(b64_str).ok()?;
    if decoded.len() > MAX_CLIPBOARD_BYTES {
        return None;
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mux_web::crypto::base64_encode;

    #[test]
    fn detects_bel_and_st_terminated_sequences() {
        let mut scanner = Osc52Scanner::new();
        let hello = base64_encode(b"hello world");
        let second = base64_encode("café 🚀".as_bytes());
        let stream = format!("noise\x1b]52;c;{hello}\x07more\x1b]52;p;{second}\x1b\\tail");
        assert_eq!(
            scanner.scan(stream.as_bytes()),
            vec!["hello world".to_owned(), "café 🚀".to_owned()]
        );
    }

    #[test]
    fn handles_arbitrary_byte_by_byte_chunk_splitting() {
        let mut scanner = Osc52Scanner::new();
        let payload = format!("\x1b]52;c;{}\x1b\\", base64_encode(b"split across chunks"));
        let mut collected = Vec::new();
        for chunk in payload.as_bytes().chunks(1) {
            collected.extend(scanner.scan(chunk));
        }
        assert_eq!(collected, vec!["split across chunks".to_owned()]);
    }

    #[test]
    fn ignores_clipboard_read_queries_and_invalid_utf8_or_base64() {
        let mut scanner = Osc52Scanner::new();
        let invalid_utf8 = base64_encode(&[0xff, 0xfe, 0xfd]);
        let valid = base64_encode(b"kept");
        let stream = format!(
            "\x1b]52;c;?\x07\x1b]52;c;not!base64\x07\x1b]52;c;{invalid_utf8}\x1b\\\x1b]52;c;{valid}\x07"
        );
        assert_eq!(scanner.scan(stream.as_bytes()), vec!["kept".to_owned()]);
    }

    #[test]
    fn caps_decoded_payload_at_one_mib_and_recovers_after_overflow() {
        let mut scanner = Osc52Scanner::new();
        let exact = vec![b'a'; MAX_CLIPBOARD_BYTES];
        let exact_seq = format!("\x1b]52;c;{}\x07", base64_encode(&exact));
        let exact_out = scanner.scan(exact_seq.as_bytes());
        assert_eq!(exact_out.len(), 1);
        assert_eq!(exact_out[0].len(), MAX_CLIPBOARD_BYTES);

        let too_big = vec![b'b'; MAX_CLIPBOARD_BYTES + 1];
        let too_big_seq = format!(
            "\x1b]52;c;{}\x07\x1b]52;c;{}\x07",
            base64_encode(&too_big),
            base64_encode(b"after-overflow")
        );
        assert_eq!(
            scanner.scan(too_big_seq.as_bytes()),
            vec!["after-overflow".to_owned()]
        );
    }

    #[test]
    fn ignores_other_osc_codes_and_accepts_unpadded_base64() {
        let mut scanner = Osc52Scanner::new();
        // "hi" in base64 is "aGk=" -> unpadded "aGk"
        let stream = b"\x1b]0;window title\x07\x1b]52;c;aGk\x07";
        assert_eq!(scanner.scan(stream), vec!["hi".to_owned()]);
    }
}
