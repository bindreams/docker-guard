//! The proxy over HTTP: raw bytes in, raw bytes out, and the log.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use docker_guard::accept::Connections;
use docker_guard::docker::DockerRequest;
use docker_guard::log::Log;
use docker_guard::policy::Policy;
use docker_guard::server::{Limits, ServeError, serve};
use hyper::Method;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

#[path = "support/clock.rs"]
mod clock;
#[path = "support/fake_docker.rs"]
mod fake_docker;
#[allow(dead_code, reason = "the tests for Linux use the rest")]
#[path = "support/listener.rs"]
mod listener;
#[path = "server/log.rs"]
mod log;
#[allow(dead_code, reason = "the tests for Linux use the rest")]
#[path = "support/proxy.rs"]
mod proxy;
#[path = "server/replies.rs"]
mod replies;
#[path = "server/requests.rs"]
mod requests;

use clock::paused;
use fake_docker::{Answer, FakeDocker, Headers};
use proxy::{LogBuffer, Proxy, Reply, TRAEFIK, exchange};

/// Sending a signal, and creating a container.
const WRITES: &str = r#"
listen: tcp://0.0.0.0:2375
min-api-version: "1.40"
allow:
  - GET /version
  - method: POST
    path: /containers/{id}/kill
    params:
      id: { wildcard: "*" }
    query:
      signal: SIGUSR1
  - method: POST
    path: /containers/create
    body:
      json-schema:
        type: object
        additionalProperties: false
        properties:
          Image: { type: string }
"#;

const GET_VERSION: &str = "GET /version HTTP/1.1\r\nHost: x\r\n\r\n";
const GET_EVENTS: &str =
    "GET /events?filters=%7B%22type%22%3A%7B%22container%22%3Atrue%7D%7D HTTP/1.1\r\nHost: x\r\n\r\n";
/// The same as the proxy writes it.
const EVENTS: &str = "/events?filters=%7B%22type%22%3A%7B%22container%22%3Atrue%7D%7D";
const POST_KILL: &str = "POST /containers/x/kill?signal=SIGUSR1 HTTP/1.1\r\nHost: x\r\n\r\n";

fn answer(status: u16, headers: Headers, body: &'static str) -> Answer {
    let chunks = if body.is_empty() { vec![] } else { vec![body.into()] };
    Answer::Reply {
        status,
        headers,
        chunks,
    }
}

type Stated = (Method, &'static str, Answer);

fn version() -> Stated {
    let headers = vec![("Content-Type", "application/json"), ("Api-Version", "1.56")];
    (
        Method::GET,
        "/version",
        answer(200, headers, r#"{"ApiVersion":"1.56"}"#),
    )
}

fn ping() -> Stated {
    (Method::HEAD, "/_ping", answer(200, vec![("Api-Version", "1.56")], ""))
}

fn created() -> Stated {
    (
        Method::POST,
        "/containers/create",
        answer(201, vec![], r#"{"Id":"f00d"}"#),
    )
}

/// `POST /containers/create` with these headers and this body.
fn create(headers: &str, body: &str) -> String {
    format!("POST /containers/create HTTP/1.1\r\nHost: x\r\n{headers}\r\n{body}")
}

fn sized(body: &str) -> String {
    create(
        &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()),
        body,
    )
}

const CHUNKED_JSON: &str = "Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n";

fn sent(method: Method, target: &str, body: Option<&'static str>) -> DockerRequest {
    DockerRequest {
        method,
        target: target.to_owned(),
        body: body.map(Into::into),
    }
}

/// Reads until `text` has arrived. Panics if the connection ends before.
async fn read_past(client: &mut DuplexStream, text: &str) -> String {
    let mut read = Vec::new();
    while !String::from_utf8_lossy(&read).contains(text) {
        assert_ne!(client.read_buf(&mut read).await.unwrap(), 0, "ended after {read:?}");
    }
    String::from_utf8(read).unwrap()
}

async fn read_to_end(client: &mut DuplexStream) -> Vec<u8> {
    let mut read = Vec::new();
    client.read_to_end(&mut read).await.unwrap();
    read
}

/// Whether `future` waits when polled once.
async fn is_pending(future: impl Future) -> bool {
    tokio::select! {
        biased;
        _ = future => false,
        () = std::future::ready(()) => true,
    }
}

// The way through ======================================================================================================

fn assert_version_reply(reply: &Reply) {
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("application/json"));
    assert_eq!(reply.header("api-version"), Some("1.56"));
    assert_eq!(reply.header("connection"), Some("close"));
    assert_eq!((reply.body.as_str(), reply.whole), (r#"{"ApiVersion":"1.56"}"#, true));
}

#[skuld::test]
async fn forwards_and_replies() {
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([version()]));
    assert_version_reply(&proxy.ask(GET_VERSION).await);
    assert_eq!(proxy.docker.received(), [sent(Method::GET, "/version", None)]);
}

#[skuld::test]
async fn serves_over_tcp() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve(
        listener,
        Connections::default(),
        Arc::new(Policy::parse(TRAEFIK).unwrap()),
        Arc::new(FakeDocker::new([version()])),
        Limits::default(),
        Log::new(LogBuffer::default()),
    ));
    // Twice: the proxy goes on accepting.
    for _ in 0..2 {
        let client = tokio::net::TcpStream::connect(address).await.unwrap();
        assert_version_reply(&Reply::parse(&exchange(client, GET_VERSION).await));
    }
}

#[skuld::test]
async fn one_request_per_connection() {
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([version()]));
    let raw = exchange(proxy.arrivals.connect(), GET_VERSION.repeat(2)).await;
    assert_eq!(String::from_utf8(raw).unwrap().matches("HTTP/1.1").count(), 1);
    assert_eq!(proxy.docker.received().len(), 1);
}

#[skuld::test]
async fn docker_failures() {
    let proxy = Proxy::start(
        TRAEFIK,
        FakeDocker::new([(Method::GET, "/version", Answer::Unreachable)]),
    );
    let reply = proxy.ask(GET_VERSION).await;
    assert_eq!(reply.status, 502);
    assert_eq!(reply.header("content-type"), Some("application/json"));
    assert_eq!(
        reply.body,
        r#"{"message":"docker proxy: cannot connect to /fake/docker.sock: connection refused"}"#
    );
}

// Clients that wait, stall or leave ====================================================================================

#[skuld::test]
async fn forwarded_requests_wait_for_docker() {
    // The reply's end is what Docker holds back; its head as well, in `client_leaving_drops_dockers`.
    let (held, feed, _dropped) = Answer::open(200, vec![]);
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([(Method::GET, EVENTS, held), version()]));
    let mut waiting = proxy.send(GET_EVENTS).await;
    proxy.received(1).await;
    assert_version_reply(&proxy.ask(GET_VERSION).await);
    feed.send(Ok("late".into())).unwrap();
    drop(feed);
    let reply = Reply::parse(&read_to_end(&mut waiting).await);
    assert_eq!((reply.status, reply.body.as_str(), reply.whole), (200, "late", true));
}

/// Review Focus 1.
#[skuld::test]
async fn client_leaving_drops_dockers() {
    let (stream, feed, body_dropped) = Answer::open(200, vec![]);
    let (never, request_dropped) = Answer::never();
    let docker = FakeDocker::new([(Method::GET, EVENTS, stream), (Method::GET, "/version", never)]);
    let proxy = Proxy::start(TRAEFIK, docker);

    let mut client = proxy.send(GET_EVENTS).await;
    feed.send(Ok("first".into())).unwrap();
    read_past(&mut client, "first").await;
    drop(client);
    body_dropped.await;

    let client = proxy.send(GET_VERSION).await;
    proxy.received(2).await;
    drop(client);
    request_dropped.await;

    // A client that leaves is not a reply that was cut.
    let events: Vec<_> = proxy.log.lines().iter().map(|line| line["event"].clone()).collect();
    assert_eq!(events, ["request", "reply", "request"]);
}

const HALF_A_HEAD: &str = "GET /version HTTP/1.1\r\nHo";

fn half_a_body() -> String {
    create("Content-Type: application/json\r\nContent-Length: 13\r\n", r#"{"Imag"#)
}

/// Review Focus 3.
#[skuld::test(runtime = paused)]
async fn stalled_clients_do_not_block_others() {
    let proxy = Proxy::start(WRITES, FakeDocker::new([version()]));
    let mut in_head = proxy.send(HALF_A_HEAD).await;
    let mut in_body = proxy.send(half_a_body()).await;
    assert_version_reply(&proxy.ask(GET_VERSION).await);
    assert!(is_pending(in_head.read_u8()).await);
    assert!(is_pending(in_body.read_u8()).await);
}

/// Review Focus 3.
#[skuld::test(runtime = paused)]
async fn stalled_client_is_cut_off() {
    let own = Limits {
        client_head: Duration::from_secs(3),
        client_body: Duration::from_secs(5),
        ..Limits::default()
    };
    // The bounds a caller sets, and those of a proxy that sets none.
    for (limits, head, body) in [(own, 3, 5), (Limits::default(), 30, 30)] {
        let start = tokio::time::Instant::now();
        let proxy = Proxy::with_limits(WRITES, FakeDocker::new([]), limits);
        assert_eq!(read_to_end(&mut proxy.send(HALF_A_HEAD).await).await, b"");
        assert_eq!(start.elapsed().as_secs(), head);

        let start = tokio::time::Instant::now();
        let reply = Reply::parse(&read_to_end(&mut proxy.send(half_a_body()).await).await);
        assert_eq!(reply.status, 408);
        assert!(
            reply.body.starts_with(r#"{"message":"docker proxy: "#),
            "{}",
            reply.body
        );
        assert_eq!(start.elapsed().as_secs(), body);
        assert_eq!(proxy.docker.received(), []);
    }
}

/// Docker has 10 s to answer a request of the proxy's own.
#[skuld::test(runtime = paused)]
async fn an_unanswered_lookup_is_given_up() {
    const POLICY: &str = r#"
listen: tcp://0.0.0.0:2375
allow:
  - { method: POST, path: "/containers/{id}/start", params: { id: { container: { labels: {} } } } }
"#;
    let (never, _dropped) = Answer::never();
    let proxy = Proxy::start(POLICY, FakeDocker::new([(Method::GET, "/containers/x/json", never)]));
    let start = tokio::time::Instant::now();
    let reply = proxy.ask("POST /containers/x/start HTTP/1.1\r\nHost: x\r\n\r\n").await;
    assert_eq!(reply.status, 502);
    assert_eq!(start.elapsed().as_secs(), 10);
}

// What ends the proxy ==================================================================================================

#[skuld::test]
async fn accept_errors() {
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([version()]));
    let first = proxy.send(GET_VERSION).await;
    proxy.arrivals.fail(io::ErrorKind::ConnectionAborted.into());
    let second = proxy.send(GET_VERSION).await;
    for mut client in [first, second] {
        assert_version_reply(&Reply::parse(&read_to_end(&mut client).await));
    }

    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    proxy.arrivals.fail(io::ErrorKind::PermissionDenied.into());
    match proxy.ended.await.unwrap() {
        ServeError::Accept(error) => assert_eq!(error.kind(), io::ErrorKind::PermissionDenied),
        other => panic!("{other:?}"),
    }
}

fn main() {
    skuld::run_all();
}
