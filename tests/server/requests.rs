//! What is read from a client, and what is refused before Docker hears of it.

use super::*;

const LIMIT: usize = 1024 * 1024;

/// A document of `size` bytes that the policy allows.
fn document(size: usize) -> String {
    let frame = r#"{"Image":""}"#.len();
    format!(r#"{{"Image":"{}"}}"#, "x".repeat(size - frame))
}

fn chunked(body: &str) -> String {
    let data = format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
    create(CHUNKED_JSON, &data)
}

fn get(target: &str) -> String {
    request_line(&format!("GET {target} HTTP/1.1"))
}

fn request_line(line: &str) -> String {
    format!("{line}\r\nHost: x\r\n\r\n")
}

#[skuld::test]
async fn hostile_requests_reach_nothing() {
    let proxy = Proxy::start(WRITES, FakeDocker::new([]));
    let with = |header: &str| format!("GET /version HTTP/1.1\r\nHost: x\r\n{header}\r\n\r\n");
    let nested = format!("{}{}", "[".repeat(65), "]".repeat(65));
    let text_plain = "Content-Type: text/plain\r\nContent-Length: 13\r\n";
    let cases = [
        (get("/containers/%2Fjson"), 400),
        (get("/containers/../version"), 400),
        (request_line("POST /containers/x/%6Bill?signal=SIGUSR1 HTTP/1.1"), 400),
        (get("//version"), 400),
        (get("/version/"), 400),
        (get("/version?a=1;b=2"), 400),
        (get("/version?a=%zz"), 400),
        (get("/version?a=%ff"), 400),
        (get("/version?a=%00"), 400),
        (get("/v1.44/v1.44/version"), 403),
        (get("http://x/version"), 400),
        (request_line("OPTIONS * HTTP/1.1"), 400),
        (request_line("CONNECT x:1 HTTP/1.1"), 400),
        (request_line("GET /version HTTP/1.0"), 400),
        (with("Upgrade: tcp"), 400),
        (with("Connection: Upgrade"), 400),
        (with("Connection: close, upgrade"), 400),
        (with("Connection: close\r\nConnection: Upgrade"), 400),
        (with("Expect: 100-continue"), 400),
        (sized(&document(LIMIT + 1)), 400),
        (chunked(&document(LIMIT + 1)), 400),
        (sized(&nested), 400),
        (sized(r#"{"Image":"a","image":"b"}"#), 400),
        (sized(r#"{"Image":"a""#), 400),
        (
            request_line("POST /containers/x/kill?signal=SIGUSR1&signal=SIGUSR1 HTTP/1.1"),
            403,
        ),
        (create(text_plain, r#"{"Image":"a"}"#), 403),
        (create("Content-Length: 13\r\n", r#"{"Image":"a"}"#), 403),
        (create(CHUNKED_JSON, "zz\r\n{}\r\n0\r\n\r\n"), 400),
    ];
    for (request, status) in cases {
        let reply = proxy.ask(&request).await;
        let shown: String = request.chars().take(120).collect();
        assert_eq!(reply.status, status, "{shown}: {}", reply.body);
        assert!(
            reply.body.starts_with(r#"{"message":"docker proxy: "#),
            "{shown}: {}",
            reply.body
        );
        assert_eq!(proxy.docker.received(), [], "{shown}");
    }

    // The client closes its side before its body is whole.
    let mut client = proxy.send(half_a_body()).await;
    client.shutdown().await.unwrap();
    assert_eq!(Reply::parse(&read_to_end(&mut client).await).status, 400);
    assert_eq!(proxy.docker.received(), []);
}

#[skuld::test]
async fn body_edges() {
    let largest = document(LIMIT);
    let any_case = "Content-Type: Application/JSON; charset=utf-8\r\nContent-Length: 13\r\n";
    for (request, body) in [
        (sized(&largest), largest.as_str()),
        (chunked(&largest), &largest),
        (create(any_case, r#"{"Image":"a"}"#), r#"{"Image":"a"}"#),
    ] {
        let proxy = Proxy::start(WRITES, FakeDocker::new([created()]));
        assert_eq!(proxy.ask(&request).await.status, 201);
        let received = proxy.docker.received();
        assert_eq!(received.len(), 1);
        // Not `assert_eq`: it would print a mebibyte.
        assert!(received[0].body.as_deref() == Some(body.as_bytes()));
    }
}

#[skuld::test]
async fn the_librarys_refusals() {
    let two_lengths = |first: usize, second: usize, body: &str| {
        let lengths = format!("Content-Length: {first}\r\nContent-Length: {second}\r\n");
        create(&format!("Content-Type: application/json\r\n{lengths}"), body)
    };
    let many: String = (0..200).map(|index| format!("X-{index}: 1\r\n")).collect();
    let cases = [
        (two_lengths(1, 2, "{}"), 400),
        ("\u{1}\u{2} not HTTP\r\n\r\n".to_owned(), 400),
        (format!("GET /version HTTP/1.1\r\n{many}\r\n"), 431),
    ];
    for (request, status) in cases {
        let proxy = Proxy::start(WRITES, FakeDocker::new([]));
        let reply = proxy.ask(&request).await;
        assert_eq!((reply.status, reply.body.as_str()), (status, ""));
        let lines = proxy.log.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["event"], "connection");
        assert_eq!(proxy.docker.received(), []);
    }

    let one = [sent(Method::POST, "/containers/create", Some(r#"{"Image":"a"}"#))];
    let proxy = Proxy::start(WRITES, FakeDocker::new([created()]));
    assert_eq!(proxy.ask(two_lengths(13, 13, r#"{"Image":"a"}"#)).await.status, 201);
    assert_eq!(proxy.docker.received(), one);

    let both = format!("Content-Length: 5\r\n{CHUNKED_JSON}");
    let proxy = Proxy::start(WRITES, FakeDocker::new([created()]));
    let request = create(&both, "d\r\n{\"Image\":\"a\"}\r\n0\r\n\r\n");
    assert_eq!(proxy.ask(request).await.status, 201);
    assert_eq!(proxy.docker.received(), one);
}

#[skuld::test]
async fn empty_body_is_no_body() {
    let proxy = Proxy::start(
        WRITES,
        FakeDocker::new([(
            Method::POST,
            "/containers/x/kill?signal=SIGUSR1",
            answer(204, vec![], ""),
        )]),
    );
    let form = "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 0";
    let request = POST_KILL.replace("Host: x", &format!("Host: x\r\n{form}"));
    assert_eq!(proxy.ask(request).await.status, 204);
    let kill = sent(Method::POST, "/containers/x/kill?signal=SIGUSR1", None);
    assert_eq!(proxy.docker.received(), [kill]);
}

#[skuld::test]
async fn chunked_request_body() {
    let proxy = Proxy::start(WRITES, FakeDocker::new([created()]));
    // Two chunks, split inside a string, and a space the proxy's own document does not have.
    let request = create(CHUNKED_JSON, "8\r\n{\"Image\"\r\n6\r\n: \"a\"}\r\n0\r\n\r\n");
    assert_eq!(proxy.ask(request).await.status, 201);
    let create = sent(Method::POST, "/containers/create", Some(r#"{"Image":"a"}"#));
    assert_eq!(proxy.docker.received(), [create]);
}
