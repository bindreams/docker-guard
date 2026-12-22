//! Percent-escapes.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

/// With the letters and digits, the unreserved characters of a URI: they never need an escape.
const UNRESERVED_MARKS: &[u8] = b"-._~";

/// What [`encode`] escapes: everything that is not unreserved.
const RESERVED: &AsciiSet = &{
    let mut set = NON_ALPHANUMERIC.remove(UNRESERVED_MARKS[0]);
    let mut i = 1;
    while i < UNRESERVED_MARKS.len() {
        set = set.remove(UNRESERVED_MARKS[i]);
        i += 1;
    }
    set
};

/// Which part of a request target is being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeMode {
    /// One segment of a path: `+` stands for itself, and an escaped `/` or unreserved character is refused.
    PathSegment,
    /// A name or a value in a query: `+` is a space.
    Query,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EscapeError {
    #[error("malformed percent-escape")]
    Malformed,
    #[error("not UTF-8")]
    NotUtf8,
    #[error("control character")]
    Control,
    #[error("encoded slash")]
    EncodedSlash,
    #[error("percent-escape of an unreserved character")]
    UnreservedEscaped,
}

/// Reads the percent-escapes in `raw`. The result holds no control character, escaped or not.
pub fn decode(raw: &str, mode: DecodeMode) -> Result<String, EscapeError> {
    let mut decoded = Vec::with_capacity(raw.len());
    let mut input = raw.bytes();
    while let Some(byte) = input.next() {
        decoded.push(match byte {
            b'%' => {
                let escaped = hex_digit(input.next())? << 4 | hex_digit(input.next())?;
                if mode == DecodeMode::PathSegment {
                    if escaped == b'/' {
                        return Err(EscapeError::EncodedSlash);
                    }
                    if is_unreserved(escaped) {
                        return Err(EscapeError::UnreservedEscaped);
                    }
                }
                escaped
            }
            b'+' if mode == DecodeMode::Query => b' ',
            other => other,
        });
    }
    let decoded = String::from_utf8(decoded).map_err(|_| EscapeError::NotUtf8)?;
    if decoded.chars().any(char::is_control) {
        return Err(EscapeError::Control);
    }
    Ok(decoded)
}

/// Escapes every byte of `value` outside `A-Z a-z 0-9 - . _ ~`.
pub fn encode(value: &str) -> String {
    utf8_percent_encode(value, RESERVED).to_string()
}

fn hex_digit(byte: Option<u8>) -> Result<u8, EscapeError> {
    let digit = byte.and_then(|byte| char::from(byte).to_digit(16));
    digit.map(|digit| digit as u8).ok_or(EscapeError::Malformed)
}

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || UNRESERVED_MARKS.contains(&byte)
}

#[cfg(test)]
#[path = "escape_tests.rs"]
mod escape_tests;
