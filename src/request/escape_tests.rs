use super::*;

use DecodeMode::{PathSegment, Query};

const BOTH_MODES: [DecodeMode; 2] = [PathSegment, Query];

#[track_caller]
fn assert_decodes(mode: DecodeMode, raw: &str, expected: Result<&str, EscapeError>) {
    assert_eq!(decode(raw, mode), expected.map(str::to_owned), "{raw:?} in {mode:?}");
}

#[skuld::test]
fn decode_reads_escapes() {
    for mode in BOTH_MODES {
        assert_decodes(mode, "a%20b", Ok("a b"));
        assert_decodes(mode, "%c3%a9%C3%A9", Ok("éé"));
        assert_decodes(mode, "%25", Ok("%"));
    }
    assert_decodes(Query, "a+b", Ok("a b"));
    assert_decodes(PathSegment, "a+b", Ok("a+b"));
}

#[skuld::test]
fn decode_refuses_malformed() {
    for mode in BOTH_MODES {
        for raw in ["%", "%4", "%zz", "a%4", "%4z", "%+1", "%é", "%%41"] {
            assert_decodes(mode, raw, Err(EscapeError::Malformed));
        }
    }
}

#[skuld::test]
fn decode_refuses_non_utf8() {
    for mode in BOTH_MODES {
        assert_decodes(mode, "%ff", Err(EscapeError::NotUtf8));
        assert_decodes(mode, "%c3", Err(EscapeError::NotUtf8));
    }
}

#[skuld::test]
fn decode_refuses_control() {
    for mode in BOTH_MODES {
        // Escaped, written as it is, and a C1 control.
        for raw in ["%00", "%0a", "%7f", "a\tb", "%c2%85"] {
            assert_decodes(mode, raw, Err(EscapeError::Control));
        }
    }
}

#[skuld::test]
fn path_segment_refuses_encoded_slash() {
    for raw in ["%2F", "%2f"] {
        assert_decodes(PathSegment, raw, Err(EscapeError::EncodedSlash));
        assert_decodes(Query, raw, Ok("/"));
    }
}

#[skuld::test]
fn path_segment_refuses_unreserved_escape() {
    let cases = [
        ("%6B", "k"),
        ("%2E", "."),
        ("%7E", "~"),
        ("%41", "A"),
        ("%5a", "Z"),
        ("%30", "0"),
        ("%2D", "-"),
        ("%5F", "_"),
    ];
    for (raw, byte) in cases {
        assert_decodes(PathSegment, raw, Err(EscapeError::UnreservedEscaped));
        assert_decodes(Query, raw, Ok(byte));
    }
}

#[skuld::test]
fn encode_escapes_everything_reserved() {
    let cases = [
        ("a b", "a%20b"),
        ("x/y", "x%2Fy"),
        ("é", "%C3%A9"),
        ("sha256:ab@c", "sha256%3Aab%40c"),
        ("a&b=c#d+e?f%g", "a%26b%3Dc%23d%2Be%3Ff%25g"),
        ("A-z_0.9~", "A-z_0.9~"),
    ];
    for (value, encoded) in cases {
        assert_eq!(encode(value), encoded, "{value:?}");
        assert_decodes(Query, &encode(value), Ok(value));
    }
}
