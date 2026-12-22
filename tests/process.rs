//! The built binary, run as a person or a CI job runs it.

use std::path::Path;
use std::process::{Command, Output};

use skuld::temp_dir;

const SIGNAL_POLICY: &str = r#"
listen: tcp://0.0.0.0:2375
allow:
  - method: [GET, HEAD]
    path: /_ping
  - method: POST
    path: /containers/gateway-traefik/kill
    query:
      signal: SIGUSR1
"#;

fn check(policy: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_docker-guard"))
        .arg("check")
        .arg("--policy")
        .arg(policy)
        .output()
        .expect("the binary runs")
}

#[skuld::test]
fn check_reports_the_key_path(#[fixture(temp_dir)] dir: &Path) {
    let file = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).expect("write the policy");
        path
    };
    let run = |path: &Path| {
        let output = check(path);
        (output.status.code(), String::from_utf8(output.stderr).expect("UTF-8"))
    };

    assert_eq!(run(&file("good.yaml", SIGNAL_POLICY)), (Some(0), String::new()));

    let empty_segment = SIGNAL_POLICY.replace("/containers/gateway-traefik/kill", "/containers//kill");
    let (code, stderr) = run(&file("bad.yaml", &empty_segment));
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("allow[1].path"), "{stderr}");
    assert!(stderr.contains("empty path segment"), "the cause: {stderr}");

    let (code, stderr) = run(&dir.join("missing.yaml"));
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("missing.yaml"), "{stderr}");
}

/// 2 is what `health` exits with when no proxy runs.
#[skuld::test]
fn a_usage_error_exits_1() {
    for arguments in [
        &["health"][..],
        &["health", "--polcy", "p.yaml"],
        &["--quiet", "health"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_docker-guard"))
            .args(arguments)
            .output()
            .expect("the binary runs");
        let stderr = String::from_utf8(output.stderr).expect("UTF-8");
        assert_eq!(output.status.code(), Some(1), "{arguments:?}: {stderr}");
        assert!(stderr.contains("Usage: "), "{arguments:?}: {stderr}");
    }
}

fn main() {
    skuld::run_all();
}
