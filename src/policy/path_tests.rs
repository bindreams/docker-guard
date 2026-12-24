use super::super::TextMatcher;
use super::*;

#[skuld::test]
fn segments() {
    let written: WrittenPath = "/a b/x%y/{id}/{rest...}/json".parse().unwrap();
    let matcher = |text: &str| Matcher::Text(TextMatcher::Literal(text.into()));
    // By name, in either order.
    let params = vec![("rest".into(), matcher("r")), ("id".into(), matcher("i"))];
    let path = written.bind(params).unwrap();
    assert_eq!(
        path.segments(),
        [
            Segment::Literal("a b".into()),
            Segment::Literal("x%y".into()),
            Segment::One {
                name: "id".into(),
                matcher: matcher("i")
            },
            Segment::Many {
                name: "rest".into(),
                matcher: matcher("r")
            },
            Segment::Literal("json".into()),
        ]
    );
}
