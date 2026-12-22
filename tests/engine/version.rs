//! The version prefix and the ping that checks it.

use docker_guard::policy::Policy;
use hyper::Method;

use super::fake_docker::{Answer, FakeDocker};
use super::{decision, get, outcome, outcome_alone, own_calls, paused, ping, policy, sent};

fn since_1_40(rules: &str) -> Policy {
    let text = format!("listen: tcp://0.0.0.0:2375\nmin-api-version: '1.40'\nallow:\n{rules}");
    Policy::parse(&text).unwrap()
}

/// Docker at API version 1.56.
fn docker() -> FakeDocker {
    FakeDocker::new([ping(200, vec![("Api-Version", "1.56")])])
}

#[skuld::test]
async fn version_prefix() {
    let ranged = since_1_40("- GET /version");
    let current = policy("- GET /version");
    let cases = [
        (&ranged, "/v1.56/version", sent("/v1.56/version")),
        (&ranged, "/v1.40/version", sent("/v1.40/version")),
        (&ranged, "/v1.39/version", Err(400)),
        (&ranged, "/v1.57/version", Err(400)),
        (&current, "/v1.56/version", sent("/v1.56/version")),
        (&current, "/v1.55/version", Err(400)),
        (&current, "/v1.57/version", Err(400)),
    ];
    for (policy, path, expected) in cases {
        let docker = docker();
        assert_eq!(outcome(policy, &docker, &get(path)).await, expected, "{path}");
        assert_eq!(docker.received(), own_calls([(Method::HEAD, "/_ping")]), "{path}");
    }
    assert_eq!(outcome_alone(&ranged, &get("/version")).await, sent("/version"));
    // No rule matches, whatever the version is.
    assert_eq!(outcome_alone(&ranged, &get("/v1.39/info")).await, Err(403));
    assert_eq!(outcome_alone(&ranged, &get("/v1.56/version?x=1")).await, Err(403));
}

#[skuld::test]
async fn one_ping_for_two_rules() {
    let policy = since_1_40(
        r#"
- {method: GET, path: "/containers/{id}/json", params: {id: {container: {labels: {a: "1"}}}}}
- {method: GET, path: "/containers/{id}/json", params: {id: {container: {labels: {b: "1"}}}}}
"#,
    );
    let docker = FakeDocker::new([
        ping(200, vec![("Api-Version", "1.56")]),
        (
            Method::GET,
            "/containers/web/json",
            super::container("f00d", serde_json::json!({"b": "1"})),
        ),
    ]);
    assert_eq!(
        outcome(&policy, &docker, &get("/v1.56/containers/web/json")).await,
        sent("/v1.56/containers/f00d/json")
    );
    // The ping comes first, and the lookup has no version.
    assert_eq!(
        docker.received(),
        own_calls([(Method::HEAD, "/_ping"), (Method::GET, "/containers/web/json")])
    );
}

#[skuld::test(runtime = paused)]
async fn ping_failures() {
    let (never, dropped) = Answer::never();
    let cases = [
        ((Method::HEAD, "/_ping", Answer::Unreachable), "/fake/docker.sock"),
        ((Method::HEAD, "/_ping", never), "no answer within 10ms"),
        (ping(500, vec![("Api-Version", "1.56")]), "500"),
        (ping(200, vec![]), "Api-Version"),
        (ping(200, vec![("Api-Version", "x")]), "Api-Version"),
    ];
    let policy = since_1_40("- GET /version");
    for (answer, cause) in cases {
        let docker = FakeDocker::new([answer]);
        let refusal = decision(&policy, &docker, &get("/v1.56/version")).await.err().unwrap();
        assert_eq!(refusal.status, 502, "{cause}");
        for text in [refusal.reason.for_log(), refusal.reason.for_client()] {
            assert!(text.contains(cause), "{cause}: {text}");
        }
        assert_eq!(docker.received(), own_calls([(Method::HEAD, "/_ping")]), "{cause}");
    }
    dropped.await;
}
