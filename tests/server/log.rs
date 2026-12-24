//! The log's lines, and what a failing log does.

use std::io::Write;

use serde_json::{Value, json};

use super::replies::gone;
use super::*;

const LOOKUPS: &str = r#"
listen: tcp://0.0.0.0:2375
min-api-version: "1.40"
allow:
  - GET /version
  - method: GET
    path: /containers/{id}/json
    params:
      id: { wildcard: "*" }
    reply:
      keep: { Id: true }
  - method: POST
    path: /containers/{id}/start
    params:
      id: { container: { labels: { a: "1" } } }
"#;

const INSPECT: &str = "GET /containers/x/json HTTP/1.1\r\nHost: x\r\n\r\n";
const START: &str = "POST /containers/x/start HTTP/1.1\r\nHost: x\r\n\r\n";

fn get(target: &str) -> String {
    format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n")
}

/// The lines without their times, and with `"?"` for a reason.
fn shapes(log: &LogBuffer) -> Vec<Value> {
    let mut lines = log.lines();
    for line in &mut lines {
        let time = line.as_object_mut().unwrap().remove("time").expect("a time");
        let time = time.as_str().unwrap();
        assert!(time.ends_with('Z') && time.parse::<jiff::Timestamp>().is_ok(), "{time}");
        if line["reason"].is_string() {
            line["reason"] = "?".into();
        }
    }
    lines
}

/// The line of a request that is not forwarded.
fn refused(method: &str, path: &str, decision: &str, status: u16) -> Value {
    json!({"event": "request", "id": 1, "method": method, "path": path, "query-keys": [], "rule": null,
           "decision": decision, "status": status, "reason": "?"})
}

fn allowed(path: &str, rule: usize) -> Value {
    json!({"event": "request", "id": 1, "method": "GET", "path": path, "query-keys": [], "rule": rule,
           "decision": "allow", "status": null, "reason": null})
}

fn replied(status: u16, reason: Value) -> Value {
    json!({"event": "reply", "id": 1, "status": status, "reason": reason})
}

#[skuld::test]
async fn log_lines() {
    let missing = answer(404, vec![], r#"{"message":"No such container: x"}"#);
    let cases = [
        // Refused before a rule is tried, or for its version.
        (get("//version"), vec![], vec![refused("GET", "//version", "deny", 400)]),
        (
            get("/v1.39/version"),
            vec![ping()],
            vec![refused("GET", "/v1.39/version", "deny", 400)],
        ),
        // No rule, or no such object.
        (get("/info"), vec![], vec![refused("GET", "/info", "deny", 403)]),
        (
            START.to_owned(),
            vec![(Method::GET, "/containers/x/json", missing)],
            vec![refused("POST", "/containers/x/start", "deny", 404)],
        ),
        // The proxy's own calls fail.
        (
            get("/v1.56/version"),
            vec![(Method::HEAD, "/_ping", Answer::Unreachable)],
            vec![refused("GET", "/v1.56/version", "error", 502)],
        ),
        (
            START.to_owned(),
            vec![(Method::GET, "/containers/x/json", Answer::Unreachable)],
            vec![refused("POST", "/containers/x/start", "error", 502)],
        ),
        // Forwarded.
        (
            get("/version"),
            vec![version()],
            vec![allowed("/version", 0), replied(200, Value::Null)],
        ),
        (
            get("/version"),
            vec![(Method::GET, "/version", Answer::Unreachable)],
            vec![allowed("/version", 0), replied(502, "?".into())],
        ),
        (
            INSPECT.to_owned(),
            vec![(Method::GET, "/containers/x/json", answer(500, vec![], "{}"))],
            vec![allowed("/containers/x/json", 1), replied(500, "?".into())],
        ),
    ];
    for (request, answers, expected) in cases {
        let proxy = Proxy::start(LOOKUPS, FakeDocker::new(answers));
        proxy.ask(&request).await;
        assert_eq!(shapes(&proxy.log), expected, "{request}");
    }
}

#[skuld::test]
async fn log_of_a_cut_stream() {
    let (stream, feed, _dropped) = Answer::open(200, vec![]);
    let proxy = Proxy::start(
        LOOKUPS,
        FakeDocker::new([(Method::GET, "/containers/x/json", stream), version()]),
    );
    proxy.ask(GET_VERSION).await;
    let mut client = proxy.send(INSPECT).await;
    feed.send(Ok(r#"{"Id":"a"}"#.into())).unwrap();
    read_past(&mut client, "\"a\"").await;
    feed.send(Err(gone())).unwrap();
    read_to_end(&mut client).await;
    let lines = shapes(&proxy.log);
    // The second request of this proxy.
    assert_eq!(lines[2]["id"], 2);
    assert_eq!(
        lines[3],
        json!({"event": "reply", "id": 2, "status": 200, "reason": null})
    );
    assert_eq!(lines[4..], [json!({"event": "cut", "id": 2, "reason": "?"})]);
}

/// hyper refuses to write some replies. The `reply` line is there by then, and the client does not get what it says.
#[skuld::test]
async fn log_of_a_reply_hyper_refuses() {
    let proxy = Proxy::start(
        LOOKUPS,
        FakeDocker::new([(Method::GET, "/version", answer(102, vec![], ""))]),
    );
    exchange(proxy.arrivals.connect(), GET_VERSION).await;
    assert_eq!(
        shapes(&proxy.log),
        [
            allowed("/version", 0),
            replied(102, Value::Null),
            json!({"event": "cut", "id": 1, "reason": "?"})
        ]
    );
}

/// Why a document cannot be read, and none of its keys.
#[skuld::test]
async fn log_of_unreadable_documents() {
    const POLICY: &str = r#"
listen: tcp://0.0.0.0:2375
allow:
  - { method: GET, path: /events, query: { filters: { json-schema: true } } }
"#;
    let deep = "[".repeat(65);
    let documents: [(&[u8], &str); 4] = [
        (b"\"\xff\"", "not UTF-8"),
        (deep.as_bytes(), "nested deeper than 64"),
        (b"{", "not valid JSON: EOF while parsing an object at line 1 column 1"),
        (br#"{"SECRET":1,"secret":2}"#, "two keys are equal when case is ignored"),
    ];
    let reason = async |request: Vec<u8>| {
        let proxy = Proxy::start(POLICY, FakeDocker::new([]));
        proxy.ask(request).await;
        proxy.log.lines().pop().unwrap()["reason"].clone()
    };
    for (document, why) in documents {
        let head = format!(
            "POST /x HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            document.len()
        );
        assert_eq!(
            reason([head.as_bytes(), document].concat()).await,
            format!("the body cannot be read as JSON: {why}"),
        );
        // A query is UTF-8 by the time it is read as JSON.
        if std::str::from_utf8(document).is_ok() {
            let value = percent_encoding::percent_encode(document, percent_encoding::NON_ALPHANUMERIC);
            assert_eq!(
                reason(get(&format!("/events?filters={value}")).into_bytes()).await,
                format!("no rule allows this: rule 0: query parameter `filters` cannot be read as JSON: {why}"),
            );
        }
    }
}

#[skuld::test]
async fn log_of_accept_errors() {
    let proxy = Proxy::start(LOOKUPS, FakeDocker::new([version()]));
    // Errors of one connection: each is told.
    proxy.arrivals.fail(io::ErrorKind::ConnectionAborted.into());
    proxy.arrivals.fail(io::ErrorKind::ConnectionReset.into());
    assert_eq!(proxy.ask(GET_VERSION).await.status, 200);
    let mut lines = proxy.log.lines();
    for line in &mut lines {
        line.as_object_mut().unwrap().remove("time").expect("a time");
    }
    assert_eq!(
        lines[..2],
        [
            json!({"event": "accept-failed", "reason": "connection aborted"}),
            json!({"event": "accept-failed", "reason": "connection reset"}),
        ]
    );
    assert_eq!(lines[2]["event"], "request");
}

#[skuld::test]
async fn log_of_query_keys() {
    let proxy = Proxy::start(LOOKUPS, FakeDocker::new([]));
    for (query, keys) in [
        ("b=1&a=2&b=3", json!(["b", "a", "b"])),
        ("a%20b", json!(["a b"])),
        ("a=%zz", json!(null)),
    ] {
        proxy.ask(get(&format!("/version?{query}"))).await;
        let line = proxy.log.lines().pop().unwrap();
        assert_eq!(
            (&line["query-keys"], &line["path"]),
            (&keys, &json!("/version")),
            "{query}"
        );
    }
}

#[skuld::test(runtime = paused)]
async fn log_of_connections() {
    let proxy = Proxy::start(LOOKUPS, FakeDocker::new([]));
    // A client that sends nothing: it leaves, or waits until the proxy closes.
    drop(proxy.arrivals.connect());
    read_to_end(&mut proxy.arrivals.connect()).await;
    assert_eq!(proxy.log.lines(), [] as [Value; 0]);

    let connection = json!({"event": "connection", "reason": "?"});
    // Half a head: the client leaves, or waits.
    let mut client = proxy.send(HALF_A_HEAD).await;
    client.shutdown().await.unwrap();
    read_to_end(&mut client).await;
    read_to_end(&mut proxy.send(HALF_A_HEAD).await).await;
    // A whole request whose client has left before the proxy looks at it: hyper drops it.
    let mut client = proxy.send(GET_VERSION).await;
    client.shutdown().await.unwrap();
    read_to_end(&mut client).await;
    assert_eq!(shapes(&proxy.log), [connection.clone(), connection.clone(), connection]);
}

#[skuld::test]
async fn the_request_line_comes_first() {
    let (never, dropped) = Answer::never();
    let proxy = Proxy::start(LOOKUPS, FakeDocker::new([(Method::GET, "/version", never)]));
    let client = proxy.send(GET_VERSION).await;
    proxy.received(1).await;
    assert_eq!(shapes(&proxy.log), [allowed("/version", 0)]);
    drop(client);
    dropped.await;
    assert_eq!(shapes(&proxy.log), [allowed("/version", 0)]);
}

/// Takes `lines` lines, then fails.
struct FullDisk {
    lines: usize,
}

impl Write for FullDisk {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.lines == 0 {
            return Err(io::ErrorKind::StorageFull.into());
        }
        self.lines -= bytes.iter().filter(|byte| **byte == b'\n').count();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[skuld::test]
async fn log_failure_stops_the_proxy() {
    // The first line that fails is the request's, or the reply's.
    for lines in [0, 1] {
        let sink = FullDisk { lines };
        let docker = FakeDocker::new([version()]);
        let proxy = Proxy::with_sink(TRAEFIK, docker, Limits::default(), sink, LogBuffer::default());
        let raw = exchange(proxy.arrivals.connect(), GET_VERSION).await;
        assert_eq!(raw, b"", "no reply");
        match proxy.ended.await.unwrap() {
            ServeError::Log(error) => assert_eq!(error.kind(), io::ErrorKind::StorageFull),
            other => panic!("{other:?}"),
        }
        assert_eq!(proxy.docker.received().len(), lines);
    }
}

/// Fails once, in the middle of a line.
struct FailsOnce {
    failed: bool,
    log: LogBuffer,
}

impl Write for FailsOnce {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.failed && !self.log.text().is_empty() {
            self.failed = true;
            return Err(io::ErrorKind::StorageFull.into());
        }
        self.log.write_all(&bytes[..1])?;
        Ok(1)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Another request may be at hand when the log fails, and its line would continue the broken one.
#[skuld::test]
async fn a_failed_log_takes_no_more_lines() {
    let log = LogBuffer::default();
    let sink = FailsOnce {
        failed: false,
        log: log.clone(),
    };
    let proxy = Proxy::with_sink(TRAEFIK, FakeDocker::new([version()]), Limits::default(), sink, log);
    let clients = [proxy.send(GET_VERSION).await, proxy.send(GET_VERSION).await];
    for mut client in clients {
        assert_eq!(read_to_end(&mut client).await, b"");
    }
    assert!(matches!(proxy.ended.await.unwrap(), ServeError::Log(_)));
    assert_eq!(proxy.docker.received(), []);
    assert_eq!(proxy.log.text(), "{");
}

struct Panicking;

impl Write for Panicking {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        panic!("the sink panics")
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[skuld::test]
async fn a_poisoned_log_stops_the_proxy() {
    let docker = FakeDocker::new([version()]);
    let proxy = Proxy::with_sink(TRAEFIK, docker, Limits::default(), Panicking, LogBuffer::default());
    for _ in 0..2 {
        exchange(proxy.arrivals.connect(), GET_VERSION).await;
    }
    assert!(matches!(proxy.ended.await.unwrap(), ServeError::Log(_)));
    assert_eq!(proxy.docker.received(), []);
}

#[skuld::test]
async fn the_log_holds_no_secret() {
    const POLICY: &str = r#"
listen: tcp://0.0.0.0:2375
allow:
  - method: POST
    path: /containers/{id}/kill
    params: { id: { wildcard: "*" } }
    query: { signal: SIGUSR1 }
  - method: POST
    path: /containers/create
    body:
      json-schema:
        type: object
        additionalProperties: false
        properties:
          Image: { type: string }
          Tty: { type: boolean }
  - method: GET
    path: /events
    query: { filters: { json-schema: { const: {} } } }
  - method: GET
    path: /logs
    query: { of: { container: { labels: {} } } }
"#;
    let missing = answer(404, vec![], r#"{"message":"No such container: SECRET"}"#);
    let docker = FakeDocker::new([created(), (Method::GET, "/containers/SECRET/json", missing)]);
    let proxy = Proxy::start(POLICY, docker);
    let kill = |query: &str| POST_KILL.replace("signal=SIGUSR1", query);
    let requests = [
        (kill("signal=SECRET"), 403),
        (sized(r#"{"Image":"SECRET"}"#), 201),
        (kill("signal=%zzSECRET"), 400),
        (sized(r#"{"SECRET":1,"secret":2}"#), 400),
        (sized(r#"{"Tty":"SECRET"}"#), 403),
        (sized(r#"{"image":"SECRET"}"#), 403),
        (sized("SECRET"), 400),
        (get("/events?filters=%7B%22a%22%3A%22SECRET%22%7D"), 403),
        (get("/events?filters=SECRET"), 403),
        (get("/logs?of=SECRET"), 404),
        (get("/events?filters=%7B%22SECRET%22%3A1%2C%22secret%22%3A2%7D"), 403),
    ];
    let count = requests.len();
    for (request, status) in requests {
        assert_eq!(proxy.ask(&request).await.status, status, "{request}");
    }
    let text = proxy.log.text();
    assert_eq!(text.matches("\"event\":\"request\"").count(), count, "{text}");
    assert!(!text.to_lowercase().contains("secret"), "{text}");
}
