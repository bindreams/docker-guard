use super::*;
use crate::request::EscapeError;

fn path(version: Option<&str>, segments: &[&str]) -> RequestPath {
    RequestPath {
        version: version.map(|version| version.parse().expect("a version")),
        segments: segments.iter().map(|&segment| segment.to_owned()).collect(),
    }
}

#[track_caller]
fn assert_parses(raw: &str, expected: Result<RequestPath, PathError>) {
    assert_eq!(RequestPath::parse(raw), expected, "{raw:?}");
}

#[skuld::test]
fn parses_plain_path() {
    assert_parses("/containers/json", Ok(path(None, &["containers", "json"])));
    assert_parses("/images/a%3Ab/json", Ok(path(None, &["images", "a:b", "json"])));
    assert_parses("/x+y", Ok(path(None, &["x+y"])));
}

#[skuld::test]
fn takes_the_version_prefix() {
    assert_parses(
        "/v1.44/containers/json",
        Ok(path(Some("1.44"), &["containers", "json"])),
    );
    assert_parses("/containers/v1.44", Ok(path(None, &["containers", "v1.44"])));
    // Not of the form `v`, digits and dots: an ordinary segment.
    for segment in ["v", "version", "v1.44a", "V1.44", "1.44"] {
        assert_parses(&format!("/{segment}/x"), Ok(path(None, &[segment, "x"])));
    }
}

#[skuld::test]
fn refuses_bad_shapes() {
    use PathError::{DotSegment, EmptySegment, Escape, NoSegment, NotAbsolute};

    let cases = [
        ("", NotAbsolute),
        ("containers", NotAbsolute),
        ("/", NoSegment),
        ("//x", EmptySegment),
        ("/x/", EmptySegment),
        ("/x//y", EmptySegment),
        ("/./x", DotSegment),
        ("/x/..", DotSegment),
        ("/x/%2E%2E", Escape(EscapeError::UnreservedEscaped)),
        ("/x%2Fy", Escape(EscapeError::EncodedSlash)),
        ("/x/%zz", Escape(EscapeError::Malformed)),
    ];
    for (raw, error) in cases {
        assert_parses(raw, Err(error));
    }
}

#[skuld::test]
fn refuses_malformed_version() {
    for raw in ["/v1/x", "/v1.2.3/x", "/v./x", "/v1./x", "/v.1/x", "/v4294967296.0/x"] {
        assert_parses(raw, Err(PathError::BadVersion));
    }
    assert_parses("/v1.44", Err(PathError::NoSegment));
}

#[skuld::test]
fn version_like_only_in_first_place() {
    assert_parses("/x/v1", Ok(path(None, &["x", "v1"])));
    assert_parses("/v1.44/v1", Ok(path(Some("1.44"), &["v1"])));
}

#[skuld::test]
fn api_version_reads_and_displays_major_and_minor() {
    for version in ["1.40", "1.5", "0.0", "24.0"] {
        let parsed: ApiVersion = version.parse().expect(version);
        assert_eq!(parsed.to_string(), version);
    }
    for text in ["", "1", "1.", ".1", "1.2.3", "v1.40", "+1.40", "1.+40", " 1.40", "1.-1"] {
        assert_eq!(text.parse::<ApiVersion>(), Err(PathError::BadVersion), "{text:?}");
    }
}

#[skuld::test]
fn api_versions_order_as_numbers() {
    let version = |text: &str| text.parse::<ApiVersion>().expect("a version");
    assert!(version("1.9") < version("1.40"));
    assert!(version("1.40") < version("2.0"));
    assert_eq!(version("1.40"), version("1.40"));
}
