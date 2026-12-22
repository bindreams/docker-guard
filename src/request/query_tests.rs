use super::*;
use crate::request::EscapeError;

#[track_caller]
fn assert_pairs(raw: Option<&str>, expected: &[(&str, &str)]) {
    let query = Query::parse(raw).expect("a query that parses");
    let pairs: Vec<(&str, &str)> = query.pairs().iter().map(|(name, value)| (&**name, &**value)).collect();
    assert_eq!(pairs, expected, "{raw:?}");
}

#[skuld::test]
fn absent_and_empty() {
    assert_pairs(None, &[]);
    assert_pairs(Some(""), &[]);
}

#[skuld::test]
fn reads_pairs_in_order() {
    assert_pairs(Some("b=2&a=1&b=3"), &[("b", "2"), ("a", "1"), ("b", "3")]);
}

#[skuld::test]
fn go_edge_cases() {
    assert_pairs(Some("a"), &[("a", "")]);
    assert_pairs(Some("a="), &[("a", "")]);
    assert_pairs(Some("=1"), &[("", "1")]);
    assert_pairs(Some("a=1&&b=2"), &[("a", "1"), ("b", "2")]);
    assert_pairs(Some("&"), &[]);
    assert_pairs(Some("a=b=c"), &[("a", "b=c")]);
}

#[skuld::test]
fn decodes_names_and_values() {
    assert_pairs(
        Some("a=x+y&b=%26%2F%3D&c%20d=1"),
        &[("a", "x y"), ("b", "&/="), ("c d", "1")],
    );
    // Only a `;` or `=` written as it is separates anything.
    assert_pairs(Some("a%3Db=%3B"), &[("a=b", ";")]);
}

#[skuld::test]
fn refuses() {
    let cases = [
        ("a=1;b=2", QueryError::Semicolon),
        (";", QueryError::Semicolon),
        ("a=1&b;c", QueryError::Semicolon),
        ("a=%zz", QueryError::Escape(EscapeError::Malformed)),
        ("%=1", QueryError::Escape(EscapeError::Malformed)),
        ("a=%ff", QueryError::Escape(EscapeError::NotUtf8)),
        ("%00=1", QueryError::Escape(EscapeError::Control)),
    ];
    for (raw, error) in cases {
        assert_eq!(Query::parse(Some(raw)), Err(error), "{raw:?}");
    }
}
