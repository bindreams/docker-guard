use serde_json::Value;

use super::*;

#[track_caller]
fn assert_equal_keys(document: &str, first: &str, second: &str) {
    match parse_json(document.as_bytes()) {
        Err(JsonError::EqualKeys { first: a, second: b }) => assert_eq!((&*a, &*b), (first, second), "{document}"),
        other => panic!("{document}: expected EqualKeys, got {other:?}"),
    }
}

#[track_caller]
fn assert_syntax_error(document: &str) {
    let result = parse_json(document.as_bytes());
    assert!(matches!(result, Err(JsonError::Syntax(_))), "{document}: {result:?}");
}

#[skuld::test]
fn accepts_ordinary_documents() {
    let documents = [
        r#"{"a":[1,-2,2.5,true,false,null,"text",{"b":[[],{}]}],"c":"\u00e9\n","d":{"e":1e3}}"#,
        "[]",
        r#""a string""#,
        "0",
        " {} \r\n",
        // One name in different objects is not a repeat.
        r#"{"a":{"a":1},"b":[{"a":1},{"A":2}]}"#,
        // Go folds neither into the other.
        r#"{"é":1,"É":2}"#,
    ];
    for document in documents {
        let expected: Value = serde_json::from_str(document).expect("a document");
        let parsed = parse_json(document.as_bytes()).expect(document);
        assert_eq!(parsed, expected, "{document}");
    }
}

#[skuld::test]
fn refuses_malformed_documents() {
    for document in [
        "",
        " ",
        "{",
        "[1,]",
        r#"{"a"}"#,
        "'a'",
        "NaN",
        "\u{feff}{}",
        r#""\ud800""#,
    ] {
        assert_syntax_error(document);
    }
}

#[skuld::test]
fn refuses_non_utf8() {
    let result = parse_json(b"{\"a\":\"\xff\"}");
    assert!(matches!(result, Err(JsonError::NotUtf8)), "{result:?}");
}

#[skuld::test]
fn refuses_trailing_data() {
    assert_syntax_error("{} {}");
    assert_syntax_error("{}x");
}

#[skuld::test]
fn refuses_equal_keys() {
    assert_equal_keys(r#"{"a":1,"a":2}"#, "a", "a");
    assert_equal_keys(r#"{"a":1,"b":2,"\u0061":3}"#, "a", "a");
}

#[skuld::test]
fn refuses_keys_equal_under_go_fold() {
    let cases = [
        (r#"{"Image":"ok","image":"evil"}"#, "Image", "image"),
        (r#"{"K":1,"\u212a":2}"#, "K", "\u{212a}"),
        (r#"{"s":1,"\u017f":2}"#, "s", "\u{17f}"),
    ];
    for (document, first, second) in cases {
        assert_equal_keys(document, first, second);
        assert_equal_keys(&format!(r#"{{"outer":[{document}]}}"#), first, second);
    }
}

#[skuld::test]
fn depth_limit() {
    let arrays = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let objects = |depth: usize| format!("{}{{}}{}", r#"{"a":"#.repeat(depth - 1), "}".repeat(depth - 1));
    let mixed = |depth: usize| format!("{}[]{}", r#"[{"a":"#.repeat(depth / 2), "}]".repeat(depth / 2));

    for document in [arrays(64), objects(64), mixed(63)] {
        parse_json(document.as_bytes()).expect(&document);
    }
    for document in [arrays(65), objects(65), mixed(64), arrays(100_000)] {
        let result = parse_json(document.as_bytes());
        assert!(matches!(result, Err(JsonError::TooDeep)), "{result:?}");
    }
    // Depth is nesting, not the number of arrays.
    let siblings = format!("[{}[]]", "[],".repeat(100));
    parse_json(siblings.as_bytes()).expect("siblings");
}

#[skuld::test]
fn go_fold_cases() {
    for key in ["Privileged", "privileged", "PRIVILEGED"] {
        assert_eq!(go_fold(key), "privileged", "{key}");
    }
    assert_eq!(go_fold("\u{212a}\u{17f}"), "ks");
    assert_ne!(go_fold("é"), go_fold("É"));
}

/// The number sent to Docker is the number that was checked.
#[skuld::test]
fn numbers_are_sent_as_read() {
    let numbers = [
        "9007199254740993",
        "18446744073709551615",
        "18446744073709551616",
        "-9223372036854775809",
        "0.1000000000000000055511151231257827",
        "1e308",
    ];
    for number in numbers {
        let read = parse_json(format!(r#"{{"n":{number}}}"#).as_bytes()).expect(number);
        let sent = serde_json::to_vec(&read).expect("a serialisation");
        assert_eq!(parse_json(&sent).expect(number), read, "{number}");
    }
    for number in &numbers[..2] {
        let document = format!(r#"{{"n":{number}}}"#);
        let read = parse_json(document.as_bytes()).expect(number);
        assert_eq!(serde_json::to_string(&read).expect("a serialisation"), document);
    }
    assert_syntax_error(r#"{"n":1e400}"#);
}

/// Go reads a float as the nearest 64-bit float, and so does Rust's `str::parse`.
#[skuld::test]
fn floats_are_read_as_go_reads_them() {
    for number in [
        "0.1000000000000000055511151231257827",
        "1e308",
        "18446744073709551616",
        "-9223372036854775809",
        "2.2250738585072011e-308",
        "1.00000000000000011102230246251565404236316680908203126",
        "7.2057594037927933e16",
    ] {
        let read = parse_json(number.as_bytes()).expect(number);
        let nearest: f64 = number.parse().expect("a float");
        assert_eq!(read.as_f64().map(f64::to_bits), Some(nearest.to_bits()), "{number}");
    }
}

/// Go reads `-0` into an integer field and refuses `-0.0`, which is how a float `-0` would be sent.
#[skuld::test]
fn negative_zero_is_sent_as_an_integer() {
    let read = parse_json(br#"{"n":-0}"#).expect("a document");
    assert_eq!(serde_json::to_string(&read).expect("a serialisation"), r#"{"n":0}"#);
}
