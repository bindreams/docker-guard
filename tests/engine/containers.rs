//! The `container` matcher and the lookup beneath it.

use std::time::Duration;

use docker_guard::docker::{Docker, DockerError, DockerRequest, ReplyBody};
use docker_guard::engine::{Decision, Refusal, decide};
use docker_guard::policy::Policy;
use hyper::body::Bytes;
use hyper::{Method, Response};
use serde_json::{Value, json};

use super::fake_docker::{Answer, FakeDocker};
use super::{
    OWN_CALL, container, decision, get, json_bytes, outcome, outcome_alone, own_calls, paused, policy, post, reply,
    sent,
};

const ID: &str = "4fa6e0f0c6786287e131c3852c58a2e01cc697a68231826813597e4994f1d6e2";
const LOOKUP: &str = "/containers/web/json";
const NO_SUCH: &str = r#"{"message":"No such container: web"}"#;
/// The largest reply the proxy reads.
const LIMIT: usize = 4 * 1024 * 1024;

/// Starting a container that has these labels.
fn start(labels: &str) -> Policy {
    policy(&start_rule(labels))
}

fn start_rule(labels: &str) -> String {
    format!(
        "- {{method: POST, path: '/containers/{{id}}/start', params: {{id: {{container: {{labels: {labels}}}}}}}}}\n"
    )
}

fn docker(answer: Answer) -> FakeDocker {
    FakeDocker::new([(Method::GET, LOOKUP, answer)])
}

async fn start_web(policy: &Policy, docker: &FakeDocker) -> Result<String, u16> {
    let outcome = outcome(policy, docker, &post("/containers/web/start")).await;
    assert_eq!(docker.received(), own_calls([(Method::GET, LOOKUP)]));
    outcome
}

async fn refusal(policy: &Policy, answer: Answer) -> Refusal {
    let docker = docker(answer);
    let decision = decision(policy, &docker, &post("/containers/web/start")).await;
    assert_eq!(docker.received(), own_calls([(Method::GET, LOOKUP)]));
    decision.err().unwrap()
}

fn started() -> Result<String, u16> {
    Ok(format!("/containers/{ID}/start"))
}

#[skuld::test]
async fn container_lookup() {
    let policy = start("{managed: 'true'}");
    // A name, a prefix of the ID, and a name that needs an escape.
    for (name, lookup) in [
        ("web", LOOKUP),
        ("4fa6e0f0c678", "/containers/4fa6e0f0c678/json"),
        ("a@b", "/containers/a%40b/json"),
    ] {
        let docker = FakeDocker::new([(Method::GET, lookup, container(ID, json!({"managed": "true"})))]);
        let request = post(&format!("/containers/{name}/start"));
        assert_eq!(outcome(&policy, &docker, &request).await, started(), "{name}");
        assert_eq!(docker.received(), own_calls([(Method::GET, lookup)]));
    }
    for labels in [json!({}), json!({"managed": "false"}), json!({"Managed": "true"})] {
        assert_eq!(
            start_web(&policy, &docker(container(ID, labels.clone()))).await,
            Err(403),
            "{labels}"
        );
    }
    // Docker's labels are case-sensitive: two that differ in case are both there.
    let both = container(ID, json!({"managed": "true", "Managed": "false"}));
    assert_eq!(start_web(&policy, &docker(both)).await, started());
}

#[skuld::test]
async fn lookup_404() {
    let policy = start("{managed: 'true'}");
    let missing = refusal(&policy, reply(404, NO_SUCH)).await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.reason.for_client(), "No such container: web");
    assert!(
        !missing.reason.for_log().contains("web"),
        "{}",
        missing.reason.for_log()
    );

    for body in ["404 page not found", "{}", r#"{"message":1}"#] {
        assert_eq!(refusal(&policy, reply(404, body)).await.status, 502, "{body}");
    }
}

#[skuld::test]
async fn lookup_failures() {
    let policy = start("{managed: 'true'}");
    let failed = refusal(&policy, reply(500, "{}")).await;
    assert_eq!(failed.status, 502);
    assert!(failed.reason.for_log().contains("500"), "{}", failed.reason.for_log());
    let unreachable = refusal(&policy, Answer::Unreachable).await;
    assert_eq!(unreachable.status, 502);
    assert!(unreachable.reason.for_log().contains("/fake/docker.sock"));

    let unreadable: [Bytes; 8] = [
        "OK".into(),
        "".into(),
        "[]".into(),
        json_bytes(&json!({"Config": {"Labels": {"managed": "true"}}})),
        json_bytes(&json!({"Id": 1, "Config": {"Labels": {"managed": "true"}}})),
        json_bytes(&json!({"Id": ID, "Config": {"Labels": {"managed": "true", "n": 1}}})),
        json_bytes(&json!({"Id": ID, "Config": {"Labels": ["managed"]}})),
        json_bytes(&json!({"Id": ID, "Config": "managed"})),
    ];
    for body in unreadable {
        assert_eq!(refusal(&policy, reply(200, body.clone())).await.status, 502, "{body:?}");
    }

    let (open, feed, _) = Answer::open(200, vec![]);
    feed.send(Ok(Bytes::from_static(b"{"))).unwrap();
    let cause = std::io::Error::other("cut");
    feed.send(Err(DockerError::Connect {
        socket: "/gone.sock".into(),
        source: cause,
    }))
    .unwrap();
    let cut = refusal(&policy, open).await;
    assert_eq!(cut.status, 502);
    assert!(cut.reason.for_log().contains("/gone.sock"));
}

#[skuld::test]
async fn every_label_must_match() {
    let policy = start("{a: '1', b: {wildcard: '*'}}");
    let cases = [
        (json!({"a": "1", "b": "x"}), started()),
        (json!({"a": "1"}), Err(403)),
        (json!({"b": "x"}), Err(403)),
    ];
    for (labels, expected) in cases {
        assert_eq!(
            start_web(&policy, &docker(container(ID, labels.clone()))).await,
            expected,
            "{labels}"
        );
    }

    let any = start("{}");
    for inspect in [
        json!({"Id": ID}),
        json!({"Id": ID, "Config": null}),
        json!({"Id": ID, "Config": {}}),
        json!({"Id": ID, "Config": {"Labels": null}}),
    ] {
        let answer = || docker(reply(200, json_bytes(&inspect)));
        assert_eq!(start_web(&policy, &answer()).await, Err(403), "{inspect}");
        // A matcher with no label asks only that the container exists.
        assert_eq!(start_web(&any, &answer()).await, started(), "{inspect}");
    }
}

#[skuld::test]
async fn container_on_a_query_parameter() {
    let policy =
        policy("- {method: POST, path: /commit, query: {container: {container: {labels: {managed: 'true'}}}}}");
    let docker = docker(container(ID, json!({"managed": "true"})));
    assert_eq!(
        outcome(&policy, &docker, &post("/commit?container=web")).await,
        Ok(format!("/commit?container={ID}"))
    );
    assert_eq!(docker.received(), own_calls([(Method::GET, LOOKUP)]));
    // Docker answers a lookup of `/web`, `web/` or `../info` with a redirect to another path.
    for name in ["", ".", "..", "/web", "web/", "../info", "a/b"] {
        // A version prefix causes no ping either.
        for prefix in ["", "/v1.44"] {
            let request = post(&format!("{prefix}/commit?container={name}"));
            assert_eq!(outcome_alone(&policy, &request).await, Err(403), "{prefix} {name:?}");
        }
    }
    // A `?` cannot leave the segment of the lookup.
    let docker = FakeDocker::new([(Method::GET, "/containers/web%3Fx/json", reply(404, NO_SUCH))]);
    let request = post("/commit?container=web%3Fx");
    assert_eq!(outcome(&policy, &docker, &request).await, Err(404));
}

#[skuld::test]
async fn lookup_runs_last() {
    let policy = policy(
        r#"
- method: POST
  path: /containers/{id}/stop
  params: {id: {container: {labels: {managed: "true"}}}}
  query: {t: {regex: "[0-9]+"}}
"#,
    );
    assert_eq!(
        outcome_alone(&policy, &post("/containers/web/stop?t=x")).await,
        Err(403)
    );
    assert_eq!(outcome_alone(&policy, &post("/containers/web/stop")).await, Err(403));
    assert_eq!(outcome_alone(&policy, &get("/containers/web/stop?t=1")).await, Err(403));
    let docker = docker(container(ID, json!({"managed": "true"})));
    assert_eq!(
        outcome(&policy, &docker, &post("/containers/web/stop?t=1")).await,
        Ok(format!("/containers/{ID}/stop?t=1"))
    );
}

#[skuld::test]
async fn lookup_runs_once_for_two_rules() {
    let two = policy(&(start_rule("{a: '1'}") + &start_rule("{b: '1'}")));
    // `start_web` asserts the one lookup.
    assert_eq!(
        start_web(&two, &docker(container(ID, json!({"b": "1"})))).await,
        started()
    );
    assert_eq!(start_web(&two, &docker(container(ID, json!({})))).await, Err(403));

    let then_literal = policy(&(start_rule("{a: '1'}") + "- POST /containers/web/start\n"));
    assert_eq!(
        start_web(&then_literal, &docker(reply(404, NO_SUCH))).await,
        sent("/containers/web/start")
    );
    assert_eq!(start_web(&then_literal, &docker(reply(500, "{}"))).await, Err(502));
}

/// One rule can name two containers: each is looked up, and a 404 on either counts.
#[skuld::test]
async fn two_containers_in_one_request() {
    let policy = policy(
        r#"
- method: POST
  path: /containers/{id}/join
  params: {id: {container: {labels: {}}}}
  query: {with: {container: {labels: {}}}}
"#,
    );
    let answers = |other: Answer| {
        FakeDocker::new([
            (Method::GET, LOOKUP, container(ID, Value::Null)),
            (Method::GET, "/containers/db/json", other),
        ])
    };
    let request = post("/containers/web/join?with=db");
    let docker = answers(container("beef", Value::Null));
    assert_eq!(
        outcome(&policy, &docker, &request).await,
        Ok(format!("/containers/{ID}/join?with=beef"))
    );
    assert_eq!(
        docker.received(),
        own_calls([(Method::GET, LOOKUP), (Method::GET, "/containers/db/json")])
    );
    assert_eq!(
        outcome(&policy, &answers(reply(404, NO_SUCH)), &request).await,
        Err(404)
    );
}

#[skuld::test(runtime = paused)]
async fn own_calls_are_bounded() {
    let policy = start("{}");
    let (never, dropped) = Answer::never();
    let unanswered = refusal(&policy, never).await;
    assert_eq!(unanswered.status, 502);
    assert!(unanswered.reason.for_log().contains("no answer within 10ms"));
    dropped.await;

    let (open, feed, dropped) = Answer::open(200, vec![]);
    feed.send(Ok(json_bytes(&json!({"Id": ID})))).unwrap();
    let unfinished = refusal(&policy, open).await;
    assert_eq!(unfinished.status, 502);
    assert!(unfinished.reason.for_log().contains("no answer within 10ms"));
    dropped.await;
}

/// Docker whose heads come late. The bodies are the fake's.
struct LateHead(FakeDocker, Duration);

impl Docker for LateHead {
    async fn send(&self, request: DockerRequest) -> Result<Response<ReplyBody>, DockerError> {
        tokio::time::sleep(self.1).await;
        self.0.send(request).await
    }
}

#[skuld::test(runtime = paused)]
async fn one_bound_covers_the_head_and_the_body() {
    let policy = start("{}");
    let (open, _feed, dropped) = Answer::open(200, vec![]);
    let docker = LateHead(docker(open), OWN_CALL * 3 / 5);
    let start = tokio::time::Instant::now();
    let decision = decide(&policy, &post("/containers/web/start"), &docker, OWN_CALL).await;
    assert_eq!(start.elapsed(), OWN_CALL);
    assert!(matches!(decision, Decision::Refuse(Refusal { status, .. }) if status == 502));
    dropped.await;
}

#[skuld::test]
async fn lookup_reply_size() {
    let policy = start("{}");
    let sized = |size: usize| {
        let mut body = json!({"Id": ID}).to_string();
        body.push_str(&" ".repeat(size - body.len()));
        let mut first = Bytes::from(body);
        let second = first.split_off(size / 2);
        Answer::Reply {
            status: 200,
            headers: vec![],
            chunks: vec![first, second],
        }
    };
    assert_eq!(start_web(&policy, &docker(sized(LIMIT))).await, started());
    assert_eq!(start_web(&policy, &docker(sized(LIMIT + 1))).await, Err(502));
}
