use std::collections::BTreeMap;
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use http_body_util::BodyExt;
use http_body_util::channel::{Channel, Sender};
use hyper::body::Frame;
use serde_json::{Value, json};

use super::*;
use crate::engine::{Miss, Reason, RuleMiss};

const LIMIT: usize = 4 * 1024 * 1024;
const FIRST: &str = r#"{"Id":"a","Env":["secret"]}"#;

// Docker's side ========================================================================================================

/// Feeds the body of Docker's reply: dropping it ends the body, `abort` makes it fail.
type Feed = Sender<Bytes, DockerError>;

fn open(status: u16, headers: &[(&str, &str)]) -> (Response<ReplyBody>, Feed) {
    let (feed, body) = Channel::new(16);
    let head = headers
        .iter()
        .fold(Response::builder().status(status), |head, (name, value)| {
            head.header(*name, *value)
        });
    (head.body(body.boxed()).unwrap(), feed)
}

fn send(feed: &mut Feed, chunk: impl Into<Bytes>) {
    feed.try_send(Frame::data(chunk.into())).unwrap();
}

/// A reply whose body has these chunks and ends.
fn whole(status: u16, headers: &[(&str, &str)], chunks: &[&str]) -> Response<ReplyBody> {
    let (reply, mut feed) = open(status, headers);
    for chunk in chunks {
        send(&mut feed, chunk.to_string());
    }
    reply
}

fn gone() -> DockerError {
    DockerError::Connect {
        socket: "/gone.sock".into(),
        source: std::io::ErrorKind::ConnectionReset.into(),
    }
}

/// A JSON object of `size` bytes with an `Id`.
fn sized(size: usize) -> String {
    let frame = r#"{"Id":"big","Env":""}"#.len();
    format!(r#"{{"Id":"big","Env":"{}"}}"#, "x".repeat(size - frame))
}

// The client's side ====================================================================================================

/// The output of a future that has nothing left to wait for.
#[track_caller]
fn now<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("still waiting"),
    }
}

/// Keeps `Id`.
fn id() -> Option<Arc<KeepTree>> {
    let fields = BTreeMap::from([("Id".to_owned(), KeepTree::All)]);
    Some(Arc::new(KeepTree::Fields(fields)))
}

struct Client {
    response: Response<ClientBody>,
    failure: Option<ReplyFailure>,
    cuts: Arc<Mutex<Vec<ReplyFailure>>>,
}

#[track_caller]
fn passed(reply: Response<ReplyBody>, keep: Option<Arc<KeepTree>>) -> Client {
    let cuts = Arc::new(Mutex::new(Vec::new()));
    let report = Arc::clone(&cuts);
    let on_cut: CutReport = Box::new(move |failure| report.lock().unwrap().push(failure));
    let ClientReply { response, failure } = now(pass(reply, keep, on_cut));
    Client {
        response,
        failure,
        cuts,
    }
}

impl Client {
    fn status(&self) -> u16 {
        self.response.status().as_u16()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.response.headers().get(name).map(|value| value.to_str().unwrap())
    }

    /// The next chunk, which must be there already.
    #[track_caller]
    fn chunk(&mut self) -> Option<Result<Bytes, ReplyError>> {
        now(self.response.body_mut().frame()).map(|frame| frame.map(|frame| frame.into_data().unwrap()))
    }

    /// The next chunk as the one JSON document it must be.
    #[track_caller]
    fn document(&mut self) -> Value {
        serde_json::from_slice(&self.chunk().expect("a document").unwrap()).unwrap()
    }

    #[track_caller]
    fn assert_waiting(&mut self) {
        let frame = pin!(self.response.body_mut().frame()).poll(&mut Context::from_waker(Waker::noop()));
        assert!(frame.is_pending(), "{frame:?}");
    }

    /// The body goes on to its regular end, and no failure is known.
    #[track_caller]
    fn assert_ends(&mut self) {
        assert!(self.chunk().is_none());
        assert!(self.failure.is_none(), "{:?}", self.failure);
        assert!(self.cuts.lock().unwrap().is_empty());
    }

    /// The body ends here with an error, which was reported once. Returns the report.
    #[track_caller]
    fn cut(&mut self) -> ReplyFailure {
        let ReplyError(ended_with) = self.chunk().expect("an error").unwrap_err();
        assert!(self.failure.is_none(), "{:?}", self.failure);
        let mut cuts = self.cuts.lock().unwrap();
        assert_eq!(cuts.len(), 1);
        let reported = cuts.remove(0);
        assert_eq!(format!("{reported:?}"), format!("{ended_with:?}"));
        reported
    }

    /// The whole body as the proxy's own message, with the failure known at the head.
    #[track_caller]
    fn failed(&mut self) -> (String, ReplyFailure) {
        assert_eq!(self.header("content-type"), Some("application/json"));
        let message = message(&self.document());
        assert!(self.chunk().is_none());
        assert!(self.cuts.lock().unwrap().is_empty(), "it is not a cut too");
        (message, self.failure.take().expect("a failure"))
    }
}

/// The text of a document that is `{"message": <text>}` and nothing else.
#[track_caller]
fn message(document: &Value) -> String {
    let text = document["message"].as_str().expect("a message");
    assert_eq!(*document, json!({"message": text}));
    text.to_owned()
}

fn is_not_json(failure: &ReplyFailure) -> bool {
    matches!(failure, ReplyFailure::Document(fault) if matches!(**fault, AnswerFault::NotJson(_)))
}

fn is_too_large(failure: &ReplyFailure) -> bool {
    matches!(failure, ReplyFailure::Document(fault) if matches!(**fault, AnswerFault::TooLarge { limit: LIMIT }))
}

// Without a keep =======================================================================================================

#[skuld::test]
fn passes_status_headers_and_body() {
    let connection = [
        ("Connection", "keep-alive"),
        ("Keep-Alive", "timeout=5"),
        ("Proxy-Authenticate", "Basic"),
        ("Proxy-Authorization", "Basic eA=="),
        ("TE", "trailers"),
        ("Trailer", "X-Sum"),
        ("Transfer-Encoding", "chunked"),
        ("Upgrade", "tcp"),
    ];
    let rest = [
        ("Api-Version", "1.56"),
        ("Docker-Experimental", "false"),
        ("Swarm", "inactive"),
        ("Content-Type", "application/json"),
        ("Content-Length", "9"),
    ];
    let mut client = passed(
        whole(201, &[&connection[..], &rest].concat(), &["{\"a", "\":1", "} \n"]),
        None,
    );
    assert_eq!(client.status(), 201);
    for (name, value) in rest {
        assert_eq!(client.header(name), Some(value));
    }
    assert_eq!(client.response.headers().len(), rest.len());
    for chunk in ["{\"a", "\":1", "} \n"] {
        assert_eq!(client.chunk().unwrap().unwrap(), chunk);
    }
    client.assert_ends();
}

#[skuld::test]
fn passes_each_chunk_as_it_arrives() {
    let (reply, mut feed) = open(200, &[]);
    let mut client = passed(reply, None);
    for chunk in ["not", " JSON"] {
        client.assert_waiting();
        send(&mut feed, chunk);
        assert_eq!(client.chunk().unwrap().unwrap(), chunk);
    }
    drop(feed);
    client.assert_ends();
}

#[skuld::test]
fn body_failure_without_keep() {
    let (reply, mut feed) = open(200, &[]);
    send(&mut feed, "one");
    send(&mut feed, "two");
    feed.abort(gone());
    let mut client = passed(reply, None);
    assert_eq!(client.chunk().unwrap().unwrap(), "one");
    assert_eq!(client.chunk().unwrap().unwrap(), "two");
    let failure = client.cut();
    assert!(matches!(&failure, ReplyFailure::Body(error) if matches!(**error, DockerError::Connect { .. })));
}

// With a keep ==========================================================================================================

#[skuld::test]
fn keep_filters_one_document() {
    let headers = [("Api-Version", "1.56"), ("Connection", "close")];
    let chunks = [r#"{"Id":"a b"#, r#" c","Env":["se"#, "cret\"]}\n"];
    let mut client = passed(whole(200, &headers, &chunks), id());
    assert_eq!(client.status(), 200);
    assert_eq!(client.header("api-version"), Some("1.56"));
    assert_eq!(client.header("connection"), None);
    assert_eq!(client.document(), json!({"Id": "a b c"}));
    client.assert_ends();
}

#[skuld::test]
fn keep_filters_each_document_of_a_stream() {
    let (reply, mut feed) = open(200, &[]);
    send(&mut feed, FIRST);
    // The first document is out before its newline is in.
    let mut client = passed(reply, id());
    assert_eq!(client.document(), json!({"Id": "a"}));
    for id in ["b", "c"] {
        send(&mut feed, format!("\n{{\"Env\":[\"secret\"],\"Id\":\"{id}\""));
        client.assert_waiting();
        send(&mut feed, "}");
        assert_eq!(client.document(), json!({"Id": id}));
    }
    send(&mut feed, "\n");
    client.assert_waiting();
    drop(feed);
    client.assert_ends();
}

/// A client that reads lines, as Docker's own stream allows, finds one document on each.
#[skuld::test]
fn keep_writes_a_document_a_line() {
    let mut client = passed(whole(200, &[], &[FIRST, FIRST]), id());
    for _ in 0..2 {
        assert_eq!(client.chunk().unwrap().unwrap(), "{\"Id\":\"a\"}\n");
    }
    client.assert_ends();
}

#[skuld::test]
fn keep_on_an_array() {
    let list = r#"[{"Id":"a","Env":["secret"]},{"Env":[],"Id":"b"}]"#;
    let mut client = passed(whole(200, &[], &[list]), id());
    assert_eq!(client.document(), json!([{"Id": "a"}, {"Id": "b"}]));
    client.assert_ends();
}

#[skuld::test]
fn keep_on_empty_body() {
    // A 304 answers a start of a container that runs, a 404 without a body a `HEAD`.
    for (status, chunks) in [
        (200, &[][..]),
        (204, &[]),
        (304, &[]),
        (404, &[]),
        (200, &[" \r\n", "\t"]),
    ] {
        let mut client = passed(whole(status, &[("Api-Version", "1.56")], chunks), id());
        assert_eq!(client.status(), status);
        assert_eq!(client.header("api-version"), Some("1.56"));
        client.assert_ends();
    }
}

/// Go writes an empty list as `null`: Docker does for the changes of a container that has none.
#[skuld::test]
fn keep_on_null() {
    let mut client = passed(whole(200, &[], &["null\n"]), id());
    assert_eq!(client.status(), 200);
    assert_eq!(client.document(), Value::Null);
    client.assert_ends();
}

#[skuld::test]
fn keep_does_not_depend_on_the_chunks() {
    let document = r#"{"Id":[-1,1.5,-2.5e+10,1E-5,0,"\u00e9\ud83d\ude00\n",true,false,null]}"#;
    let expected: Value = serde_json::from_str(document).unwrap();
    for at in 1..document.len() {
        let (head, tail) = document.split_at(at);
        let mut client = passed(whole(200, &[], &[head, tail]), id());
        assert_eq!(client.status(), 200, "{head}");
        assert_eq!(client.document(), expected, "{head}");
        client.assert_ends();
    }
}

/// Docker sends the head of `/events` and of a container's `wait` long before the first document, and a client may act
/// on it: it starts the container it waits for.
#[skuld::test]
fn keep_sends_the_head_before_a_document() {
    let (reply, mut feed) = open(200, &[("Api-Version", "1.56")]);
    let mut client = passed(reply, id());
    assert_eq!(client.status(), 200);
    assert_eq!(client.header("api-version"), Some("1.56"));
    client.assert_waiting();
    send(&mut feed, FIRST);
    assert_eq!(client.document(), json!({"Id": "a"}));
    drop(feed);
    client.assert_ends();
}

#[skuld::test]
fn keep_body_failure_in_an_error_reply() {
    let (reply, mut feed) = open(500, &[]);
    send(&mut feed, "{\"message\":");
    feed.abort(gone());
    let mut client = passed(reply, id());
    assert_eq!(client.status(), 502);
    let (message, failure) = client.failed();
    assert!(message.contains("/gone.sock"), "{message}");
    assert!(matches!(failure, ReplyFailure::Body(_)));
}

#[skuld::test]
fn keep_bad_document() {
    let cut = |before: Option<&'static str>, bad: &str| {
        let (reply, mut feed) = open(200, &[]);
        if let Some(before) = before {
            send(&mut feed, before);
        }
        send(&mut feed, bad.to_owned());
        let mut client = passed(reply, id());
        assert_eq!(client.status(), 200);
        if before.is_some() {
            assert_eq!(client.document(), json!({"Id": "a"}));
        }
        // The body is still open: a bad document does not wait for more bytes.
        let failure = client.cut();
        drop(feed);
        failure
    };
    for before in [None, Some(FIRST)] {
        assert!(is_not_json(&cut(before, "OK")));
        assert!(matches!(cut(before, "\"OK\""), ReplyFailure::NothingKept));
        assert!(is_too_large(&cut(before, &sized(LIMIT + 1))));
        // One that is over the limit before it is complete.
        assert!(is_too_large(&cut(before, &sized(LIMIT + 2)[..LIMIT + 1])));
    }
    // A number is whole when something follows it.
    assert!(matches!(cut(Some(FIRST), "1 "), ReplyFailure::NothingKept));
}

#[skuld::test]
fn keep_document_that_breaks_off() {
    for before in ["", FIRST] {
        let part = format!("{before}{{\"Id\":");
        let cut = |reply| {
            let mut client = passed(reply, id());
            if !before.is_empty() {
                assert_eq!(client.document(), json!({"Id": "a"}));
            }
            client.cut()
        };
        assert!(is_not_json(&cut(whole(200, &[], &[&part]))));

        let (reply, mut feed) = open(200, &[]);
        send(&mut feed, part);
        feed.abort(gone());
        assert!(matches!(cut(reply), ReplyFailure::Body(_)));
    }
}

#[skuld::test]
fn keep_limit_is_per_document() {
    // Whitespace around a document is not part of it.
    let exact = format!("\n{}\n", sized(LIMIT));
    let (front, back) = exact.split_at(LIMIT / 2);
    for chunks in [&[exact.as_str()][..], &[front, back]] {
        let mut client = passed(whole(200, &[], chunks), id());
        assert_eq!(client.document(), json!({"Id": "big"}));
        client.assert_ends();
    }

    let mebibyte = sized(1024 * 1024);
    let five = mebibyte.repeat(5);
    for chunks in [&[mebibyte.as_str(); 5][..], &[five.as_str()]] {
        let mut client = passed(whole(200, &[], chunks), id());
        for _ in 0..5 {
            assert_eq!(client.document(), json!({"Id": "big"}));
        }
        client.assert_ends();
    }
}

#[skuld::test]
fn keep_several_documents_in_one_chunk() {
    let (reply, mut feed) = open(200, &[]);
    send(&mut feed, r#"{"Id":"a"}{"Id":"b"} {"Id":"#);
    let mut client = passed(reply, id());
    assert_eq!(client.document(), json!({"Id": "a"}));
    assert_eq!(client.document(), json!({"Id": "b"}));
    client.assert_waiting();
    send(&mut feed, "\"c\"}");
    assert_eq!(client.document(), json!({"Id": "c"}));
    drop(feed);
    client.assert_ends();
}

#[skuld::test]
fn keep_drops_content_length() {
    let length = FIRST.len().to_string();
    let mut client = passed(whole(200, &[("Content-Length", &length)], &[FIRST]), id());
    assert_eq!(client.header("content-length"), None);
    assert_eq!(client.document(), json!({"Id": "a"}));
}

#[skuld::test]
fn keep_on_error_reply() {
    let not_found = r#"{"message":"No such container: x","extra":"y"}"#;
    let length = not_found.len().to_string();
    let headers = [("Api-Version", "1.56"), ("Content-Length", length.as_str())];
    let mut client = passed(whole(404, &headers, &[not_found]), id());
    assert_eq!(client.status(), 404);
    assert_eq!(client.header("api-version"), Some("1.56"));
    assert_eq!(client.header("content-length"), None);
    assert_eq!(client.header("content-type"), Some("application/json"));
    assert_eq!(client.document(), json!({"message": "No such container: x"}));
    client.assert_ends();

    let too_large = sized(LIMIT + 1);
    for body in [
        "secret",
        r#"{"error":"secret"}"#,
        r#"{"message":["secret"]}"#,
        "\"secret\"",
        &too_large,
    ] {
        let mut client = passed(whole(500, &[("Content-Type", "text/plain")], &[body]), id());
        assert_eq!(client.status(), 500);
        let (message, failure) = client.failed();
        assert!(
            message.starts_with("docker proxy: ") && message.contains("gave no message") && !message.contains("secret"),
            "{message}"
        );
        assert!(
            matches!(
                failure,
                ReplyFailure::ErrorReply {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    ..
                }
            ),
            "{failure:?}"
        );
    }
}

// The proxy's own replies ==============================================================================================

/// The status and the message of a reply in Docker's error shape.
fn shape(mut response: Response<ClientBody>) -> (u16, String) {
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = now(response.body_mut().collect()).unwrap().to_bytes();
    let document = serde_json::from_slice(&body).unwrap();
    (response.status().as_u16(), message(&document))
}

#[skuld::test]
fn refusal_of_a_404() {
    let refused = Refusal::from(Reason::NoSuchObject {
        message: "No such container: \"x\"".to_owned(),
    });
    assert_eq!(shape(refusal(&refused)), (404, "No such container: \"x\"".to_owned()));
}

#[skuld::test]
fn refusal_shape() {
    let refused = Refusal::from(Reason::NoRule(vec![RuleMiss {
        rule: 1,
        miss: Miss::BodyRequired,
    }]));
    let expected = "docker proxy: no rule allows this: rule 1: a body is required";
    assert_eq!(shape(refusal(&refused)), (403, expected.to_owned()));
}

#[skuld::test]
fn error_shape() {
    let reply = error(StatusCode::REQUEST_TIMEOUT, "the \"body\" is late");
    assert_eq!(shape(reply), (408, "docker proxy: the \"body\" is late".to_owned()));
}
