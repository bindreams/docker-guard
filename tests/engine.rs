//! What is sent to Docker, and what is refused, for a request and a policy.

use std::sync::Arc;
use std::time::Duration;

use docker_guard::docker::DockerRequest;
use docker_guard::engine::{Body, ClientRequest, Decision, Refusal, decide};
use docker_guard::policy::{KeepTree, Policy};
use docker_guard::request::{Query, RequestPath};
use hyper::Method;
use hyper::body::Bytes;
use serde_json::{Value, json};

#[path = "engine/containers.rs"]
mod containers;
#[path = "support/fake_docker.rs"]
mod fake_docker;
#[path = "engine/matching.rs"]
mod matching;
#[path = "engine/policies.rs"]
mod policies;
#[path = "engine/version.rs"]
mod version;

use fake_docker::{Answer, FakeDocker, Headers};

const OWN_CALL: Duration = Duration::from_millis(10);

/// The clock moves to the next timer when nothing else can run.
fn paused() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

/// A policy with these entries of `allow`.
fn policy(rules: &str) -> Policy {
    Policy::parse(&format!("listen: tcp://0.0.0.0:2375\nallow:\n{rules}")).unwrap()
}

/// A request without a body.
fn request(method: Method, target: &str) -> ClientRequest {
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };
    ClientRequest {
        method,
        path: RequestPath::parse(path).unwrap(),
        query: Query::parse(query).unwrap(),
        body: Body::None,
    }
}

fn get(target: &str) -> ClientRequest {
    request(Method::GET, target)
}

fn post(target: &str) -> ClientRequest {
    request(Method::POST, target)
}

struct Forward {
    rule: usize,
    request: DockerRequest,
    keep: Option<Arc<KeepTree>>,
}

async fn decision(policy: &Policy, docker: &FakeDocker, request: &ClientRequest) -> Result<Forward, Refusal> {
    match decide(policy, request, docker, OWN_CALL).await {
        Decision::Forward { rule, request, keep } => Ok(Forward { rule, request, keep }),
        Decision::Refuse(refusal) => Err(refusal),
    }
}

/// The target of the forwarded request, or the status of the refusal.
async fn outcome(policy: &Policy, docker: &FakeDocker, request: &ClientRequest) -> Result<String, u16> {
    let forward = decision(policy, docker, request)
        .await
        .map_err(|refusal| refusal.status.as_u16())?;
    assert_eq!(forward.request.method, request.method);
    Ok(forward.request.target)
}

/// [`outcome`], where Docker must not be asked anything.
async fn outcome_alone(policy: &Policy, request: &ClientRequest) -> Result<String, u16> {
    let docker = FakeDocker::new([]);
    let outcome = outcome(policy, &docker, request).await;
    assert_eq!(docker.received(), [], "{request:?}");
    outcome
}

fn sent(target: &str) -> Result<String, u16> {
    Ok(target.to_owned())
}

/// The proxy's own calls, which have no body.
fn own_calls<const N: usize>(calls: [(Method, &str); N]) -> Vec<DockerRequest> {
    calls
        .map(|(method, target)| DockerRequest {
            method,
            target: target.to_owned(),
            body: None,
        })
        .into()
}

fn reply(status: u16, body: impl Into<Bytes>) -> Answer {
    Answer::Reply {
        status,
        headers: vec![],
        chunks: vec![body.into()],
    }
}

fn ping(status: u16, headers: Headers) -> (Method, &'static str, Answer) {
    let answer = Answer::Reply {
        status,
        headers,
        chunks: vec![],
    };
    (Method::HEAD, "/_ping", answer)
}

fn json_bytes(value: &Value) -> Bytes {
    Bytes::from(value.to_string())
}

/// An inspect reply.
fn container(id: &str, labels: Value) -> Answer {
    reply(200, json_bytes(&json!({"Id": id, "Config": {"Labels": labels}})))
}

fn main() {
    skuld::run_all();
}
