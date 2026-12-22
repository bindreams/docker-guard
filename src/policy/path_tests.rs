use super::*;

#[skuld::test]
fn segments() {
    let path: PathTemplate = "/a b/x%y/{id}/{rest...}/json".parse().unwrap();
    assert_eq!(
        path.segments(),
        [
            Segment::Literal("a b".into()),
            Segment::Literal("x%y".into()),
            Segment::One("id".into()),
            Segment::Many("rest".into()),
            Segment::Literal("json".into()),
        ]
    );
}
