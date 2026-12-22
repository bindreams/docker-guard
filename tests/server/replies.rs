//! How Docker's replies go out on the wire.

use docker_guard::docker::DockerError;

use super::*;

const INSPECT: &str = "GET /containers/x/json HTTP/1.1\r\nHost: x\r\n\r\n";

pub fn gone() -> DockerError {
    DockerError::Connect {
        socket: "/gone.sock".into(),
        source: io::ErrorKind::ConnectionReset.into(),
    }
}

#[skuld::test]
async fn stream_is_passed_as_it_arrives() {
    let (stream, feed, _dropped) = Answer::open(200, vec![]);
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([(Method::GET, EVENTS, stream)]));
    let mut client = proxy.send(GET_EVENTS).await;
    feed.send(Ok("{\"n\":1}\n".into())).unwrap();
    read_past(&mut client, "{\"n\":1}\n").await;
    feed.send(Ok("{\"n\":2}\n".into())).unwrap();
    read_past(&mut client, "{\"n\":2}\n").await;
}

/// The bytes are read as they are: a client takes what follows a reply without a body for the next one.
#[skuld::test]
async fn replies_without_a_body() {
    let head_ping = "HEAD /_ping HTTP/1.1\r\nHost: x\r\n\r\n";
    let cases = [
        (head_ping, Method::HEAD, "/_ping", 200, Some("2")),
        (GET_VERSION, Method::GET, "/version", 204, None),
        (GET_VERSION, Method::GET, "/version", 304, None),
        (INSPECT, Method::GET, "/containers/x/json", 304, None),
    ];
    for (request, method, target, status, length) in cases {
        let headers = length.map(|length| ("Content-Length", length)).into_iter().collect();
        let proxy = Proxy::start(
            TRAEFIK,
            FakeDocker::new([(method, target, answer(status, headers, ""))]),
        );
        let raw = exchange(proxy.arrivals.connect(), request).await;
        let reply = Reply::parse(&raw);
        assert_eq!(reply.status, status, "{request}");
        assert!(raw.ends_with(b"\r\n\r\n"), "{request}: {raw:?}");
        assert_eq!(reply.header("content-length"), length, "{request}");
        assert_eq!(reply.header("transfer-encoding"), None, "{request}");
    }
}

#[skuld::test]
async fn content_length_is_passed_on() {
    let headers = vec![("Content-Length", "2")];
    let docker = FakeDocker::new([(Method::GET, "/version", answer(200, headers, "{}"))]);
    let reply = Proxy::start(TRAEFIK, docker).ask(GET_VERSION).await;
    assert_eq!(reply.header("content-length"), Some("2"));
    assert_eq!(reply.header("transfer-encoding"), None);
    assert_eq!(reply.body, "{}");
}

/// A client may act on the head: it starts the container whose `wait` it has called.
#[skuld::test]
async fn kept_reply_sends_its_head_first() {
    let (stream, feed, _dropped) = Answer::open(200, vec![]);
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([(Method::GET, "/containers/x/json", stream)]));
    let mut client = proxy.send(INSPECT).await;
    read_past(&mut client, "\r\n\r\n").await;
    feed.send(Ok(r#"{"Id":"a"}"#.into())).unwrap();
    read_past(&mut client, "{\"Id\":\"a\"}\n").await;

    // A bad document that arrives with the head does not take the head with it.
    let docker = FakeDocker::new([(Method::GET, "/containers/x/json", answer(200, vec![], "oops"))]);
    let reply = Proxy::start(TRAEFIK, docker).ask(INSPECT).await;
    assert_eq!((reply.status, reply.body.as_str(), reply.whole), (200, "", false));
}

/// The good document and the bad one arrive together, so both are there before anything is sent to the client.
#[skuld::test]
async fn cut_reply_keeps_what_came_before() {
    let whole = r#"{"Id":"a","Config":{"Env":["B=1"]}}"#;
    let kept = "{\"Config\":{},\"Id\":\"a\"}\n";
    let (stream, feed, _dropped) = Answer::open(200, vec![]);
    feed.send(Ok(format!("{whole}oops").into())).unwrap();
    let docker = FakeDocker::new([(Method::GET, "/containers/x/json", stream)]);
    let reply = Proxy::start(TRAEFIK, docker).ask(INSPECT).await;
    assert_eq!((reply.status, reply.body.as_str(), reply.whole), (200, kept, false));

    // Without a `keep`, and with more before the failure than the pipe to the client holds.
    let large = "x".repeat(1024 * 1024);
    let (stream, feed, _dropped) = Answer::open(200, vec![]);
    feed.send(Ok(large.clone().into())).unwrap();
    feed.send(Err(gone())).unwrap();
    let docker = FakeDocker::new([(Method::GET, EVENTS, stream)]);
    let reply = Proxy::start(TRAEFIK, docker).ask(GET_EVENTS).await;
    assert_eq!((reply.status, reply.whole), (200, false));
    assert!(reply.body == large, "{} bytes", reply.body.len());
}
