//! Whole policies, and the reasons a refusal gives.

use docker_guard::engine::{Body, ClientRequest, Refusal};
use docker_guard::policy::Policy;
use docker_guard::request::{encode, parse_json};
use hyper::Method;
use serde_json::json;

use super::fake_docker::FakeDocker;
use super::{decision, get, outcome, outcome_alone, own_calls, ping, policy, post, reply, request, sent};

/// Gateway's policy for sending Traefik its log-rotation signal (design 8.2).
fn signal_policy() -> Policy {
    policy(
        "
- method: [GET, HEAD]
  path: /_ping
- method: POST
  path: /containers/gateway-traefik/kill
  query:
    signal: SIGUSR1
",
    )
}

fn traefik_policy() -> Policy {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/policies/traefik.yaml");
    Policy::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// The list of gateway's `test/suite-proxy.sh`, without the paths that are refused before a rule is tried.
#[skuld::test]
async fn refuses_without_asking_docker() {
    let policy = signal_policy();
    let allowed = "/containers/gateway-traefik/kill?signal=SIGUSR1";
    assert_eq!(outcome_alone(&policy, &post(allowed)).await, sent(allowed));

    let refused = [
        (Method::GET, "/containers/json"),
        (Method::GET, "/containers/gateway-traefik/json"),
        (Method::GET, "/version"),
        (Method::GET, "/info"),
        (Method::GET, "/events"),
        (Method::POST, "/containers/gateway-traefik/kill"),
        (Method::POST, "/containers/gateway-traefik/kill?signal=SIGKILL"),
        (
            Method::POST,
            "/containers/gateway-traefik/kill?signal=SIGUSR1&signal=SIGKILL",
        ),
        (Method::POST, "/containers/gateway-traefik/kill?signal=SIGUSR1&x=1"),
        (Method::POST, "/containers/gateway-traefik/kill?signal=USR1"),
        (Method::GET, "/containers/gateway-traefik/kill?signal=SIGUSR1"),
        (Method::PUT, "/containers/gateway-traefik/kill?signal=SIGUSR1"),
        (Method::POST, "/containers/gateway-signal-proxy/kill?signal=SIGUSR1"),
        (Method::POST, "/containers/gateway-traefik/stop"),
        (Method::POST, "/containers/gateway-traefik/restart"),
        (Method::DELETE, "/containers/gateway-traefik"),
        (Method::POST, "/containers/create"),
    ];
    for (method, target) in refused {
        let request = request(method.clone(), target);
        assert_eq!(outcome_alone(&policy, &request).await, Err(403), "{method} {target}");
    }
}

/// What Traefik was measured to send (design 8.1).
#[skuld::test]
async fn the_shipped_traefik_policy_allows_traefik() {
    let policy = traefik_policy();
    let id = "4fa6e0f0c6786287e131c3852c58a2e01cc697a68231826813597e4994f1d6e2";
    let inspect = format!("/v1.56/containers/{id}/json");
    let events = format!("/v1.56/events?filters={}", encode(r#"{"type":{"container":true}}"#));
    for target in [
        "/v1.56/version",
        "/v1.56/containers/json?all=1",
        inspect.as_str(),
        events.as_str(),
    ] {
        let docker = FakeDocker::new([ping(200, vec![("Api-Version", "1.56")])]);
        assert_eq!(outcome(&policy, &docker, &get(target)).await, sent(target));
        assert_eq!(docker.received(), own_calls([(Method::HEAD, "/_ping")]), "{target}");
    }
    assert_eq!(
        outcome_alone(&policy, &request(Method::HEAD, "/_ping")).await,
        sent("/_ping")
    );
}

#[skuld::test]
async fn the_shipped_traefik_policy_refuses_the_rest() {
    let policy = traefik_policy();
    let refused = [
        (Method::POST, "/version"),
        (Method::GET, "/info"),
        (Method::GET, "/networks"),
        (Method::GET, "/containers/x/logs"),
        (Method::GET, "/containers/x/json?size=1"),
        (Method::GET, "/containers/json"),
        (Method::GET, "/containers/json?all=0"),
        (Method::GET, "/containers/json?all=1&filters={}"),
        (Method::GET, "/events"),
        (Method::GET, "/events?filters={}"),
        (Method::GET, r#"/events?filters={"type":{"image":true}}"#),
        (Method::POST, "/containers/x/kill?signal=SIGUSR1"),
        (Method::DELETE, "/containers/x"),
    ];
    for (method, target) in refused {
        let request = request(method.clone(), target);
        assert_eq!(outcome_alone(&policy, &request).await, Err(403), "{method} {target}");
    }
}

#[skuld::test]
async fn the_shipped_traefik_policy_cuts_an_inspect() {
    let forward = decision(&traefik_policy(), &FakeDocker::new([]), &get("/containers/web/json"))
        .await
        .unwrap();
    let inspect = json!({
        "Id": "4fa6",
        "Name": "/web",
        "Args": ["--token=secret"],
        "State": {"Status": "running", "Pid": 42, "Health": {"Status": "healthy", "Log": [{"Output": "secret"}]}},
        "Config": {"Env": ["PASSWORD=secret"], "Labels": {"traefik.enable": "true"}},
        "HostConfig": {"Binds": ["/srv/secrets:/secrets:ro"], "NetworkMode": "site_default"},
        "Mounts": [{"Source": "/srv/secrets"}],
        "NetworkSettings": {"Networks": {"site_default": {"IPAddress": "172.18.0.2"}}},
    });
    let kept = json!({
        "Id": "4fa6",
        "Name": "/web",
        "State": {"Status": "running", "Health": {"Status": "healthy"}},
        "Config": {"Labels": {"traefik.enable": "true"}},
        "HostConfig": {"NetworkMode": "site_default"},
        "NetworkSettings": {"Networks": {"site_default": {"IPAddress": "172.18.0.2"}}},
    });
    assert_eq!(forward.keep.unwrap().filter(inspect), Some(kept));
}

/// A list entry has the container's command line, which can hold a secret. Traefik reads the ID and inspects each.
#[skuld::test]
async fn the_shipped_traefik_policy_cuts_the_list() {
    let forward = decision(&traefik_policy(), &FakeDocker::new([]), &get("/containers/json?all=1"))
        .await
        .unwrap();
    let list = json!([
        {"Id": "4fa6", "Names": ["/web"], "Command": "web --token=secret", "Mounts": [{"Source": "/srv/secrets"}]},
        {"Id": "77e1", "Names": ["/db"], "Command": "db --password=secret", "Mounts": []},
    ]);
    let kept = json!([{"Id": "4fa6"}, {"Id": "77e1"}]);
    assert_eq!(forward.keep.unwrap().filter(list), Some(kept));
}

async fn refusal(policy: &Policy, docker: &FakeDocker, request: &ClientRequest) -> Refusal {
    decision(policy, docker, request).await.err().unwrap()
}

#[skuld::test]
async fn reasons() {
    let policy = signal_policy();
    let nothing = FakeDocker::new([]);
    let absent = refusal(&policy, &nothing, &post("/containers/gateway-traefik/kill")).await;
    for text in [absent.reason.for_client(), absent.reason.for_log()] {
        assert!(
            text.contains("rule 1: query parameter `signal` is required"),
            "the first is rule 0: {text}"
        );
        assert!(!text.contains("rule 0"), "its path did not match: {text}");
    }
    let mismatch = refusal(
        &policy,
        &nothing,
        &post("/containers/gateway-traefik/kill?signal=SECRET"),
    )
    .await;
    assert!(mismatch.reason.for_client().contains("SECRET"));
    let log = mismatch.reason.for_log();
    assert!(
        log.contains("rule 1: query parameter `signal`") && !log.contains("SECRET"),
        "{log}"
    );
}

#[skuld::test]
async fn the_log_quotes_no_query_value_and_no_body() {
    let policy = policy(
        r#"
- method: POST
  path: /create
  query:
    doc: {json-schema: {type: object, additionalProperties: false, properties: {Name: {const: a}}}, required: false}
    container: {container: {labels: {}}, required: false}
  body:
    required: false
    json-schema: {type: object, additionalProperties: false, properties: {Name: {const: a}, ſECRET: true}}
"#,
    );
    let docker = FakeDocker::new([(
        Method::GET,
        "/containers/SECRET/json",
        reply(404, r#"{"message":"No such container: SECRET"}"#),
    )]);
    let documents = [
        r#"{"Name":"SECRET"}"#,
        r#"{"SECRET":1}"#,
        r#"{"SECRET":1,"secret":2}"#,
        "SECRET",
    ];
    let mut requests = vec![post("/create?container=SECRET")];
    for document in documents {
        requests.push(post(&format!("/create?doc={}", encode(document))));
        if let Ok(document) = parse_json(document.as_bytes()) {
            let body = Body::Json(document);
            requests.push(ClientRequest {
                body,
                ..post("/create")
            });
        }
    }
    for request in requests {
        let refusal = refusal(&policy, &docker, &request).await;
        let log = refusal.reason.for_log();
        assert!(!log.contains("SECRET"), "{request:?}: {log}");
    }
}
