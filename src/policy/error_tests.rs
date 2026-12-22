use super::*;

#[skuld::test]
fn what_a_person_reads() {
    let error = |at| LoadError {
        at,
        kind: LoadErrorKind::Missing,
    };
    assert_eq!(
        error(Place::Key("allow[2].query.signal".into())).to_string(),
        "allow[2].query.signal: missing"
    );
    assert_eq!(error(Place::Key(String::new())).to_string(), "top level: missing");
    let position = Place::Yaml {
        line: Some(3),
        column: Some(5),
    };
    assert_eq!(error(position).to_string(), "line 3 column 5: missing");
    let nowhere = Place::Yaml {
        line: None,
        column: None,
    };
    assert_eq!(error(nowhere).to_string(), "the file: missing");
}
