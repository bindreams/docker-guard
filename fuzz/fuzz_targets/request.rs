//! Reading a request: no input panics, and an accepted path, written again, reads as the same one.
#![no_main]

use docker_guard::request::{Query, RequestPath, encode, parse_json};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    let _ = parse_json(input);
    let Ok(text) = std::str::from_utf8(input) else {
        return;
    };
    let _ = Query::parse(Some(text));
    let Ok(path) = RequestPath::parse(text) else {
        return;
    };
    let mut written = path.version.map_or_else(String::new, |version| format!("/v{version}"));
    for segment in &path.segments {
        written.push('/');
        written.push_str(&encode(segment));
    }
    assert_eq!(RequestPath::parse(&written).as_ref(), Ok(&path), "{written:?}");
});
