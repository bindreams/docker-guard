use std::path::MAIN_SEPARATOR_STR;

use super::*;

/// The absolute path of a file with this name in the current directory.
fn here(file: &str) -> String {
    let directory = std::env::current_dir().unwrap();
    format!("{}{MAIN_SEPARATOR_STR}{file}", directory.to_str().unwrap())
}

#[skuld::test]
fn the_name_is_the_absolute_path() {
    let expected = format!("docker-guard/health/{}", here("p.yaml"));
    // No such file is there: the name is made from the path alone.
    for path in ["p.yaml".to_owned(), here("p.yaml")] {
        assert_eq!(socket_name(Path::new(&path)).unwrap(), expected, "{path}");
    }
}

#[skuld::test]
fn the_longest_name_has_107_bytes() {
    let root = here("");
    let room = 107 - "docker-guard/health/".len() - root.len();
    assert_eq!(socket_name(Path::new(&"p".repeat(room))).unwrap().len(), 107);
    let error = socket_name(Path::new(&"p".repeat(room + 1))).unwrap_err();
    assert!(matches!(error, HealthNameError::TooLong { length: 108 }), "{error:?}");
    assert!(error.to_string().contains("107"), "{error}");
}

#[skuld::test]
fn a_path_without_a_name() {
    assert!(matches!(socket_name(Path::new("")), Err(HealthNameError::Path(_))));
}

#[skuld::test]
fn a_report_reads_back_from_its_line() {
    let failed = HealthReport::Failed("Docker answered 500".into());
    for (report, line) in [(HealthReport::Ok, "ok"), (failed, "error: Docker answered 500")] {
        assert_eq!(report.to_string(), line);
        assert_eq!(line.parse::<HealthReport>().unwrap(), report);
    }
    for line in ["", "OK", "ok ", "error:", "hello"] {
        let read = line.parse::<HealthReport>();
        assert!(
            matches!(&read, Err(HealthAskError::Unreadable { line: quoted }) if quoted == line),
            "{line:?}: {read:?}"
        );
    }
}
