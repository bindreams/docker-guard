//! Running out of file descriptors. The error numbers are Linux's.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use docker_guard::accept::accept_each;
use docker_guard::health::answer;
use docker_guard::server::ServeError;
use hyper::Method;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/fake_docker.rs"]
mod fake_docker;
#[path = "../support/listener.rs"]
mod listener;
#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/proxy.rs"]
mod proxy;

use fake_docker::{Answer, FakeDocker};
use listener::listener;
use proxy::{LogBuffer, Proxy, TRAEFIK};

fn os_error(number: i32) -> io::Error {
    io::Error::from_raw_os_error(number)
}

/// The process has no file descriptor left.
fn out_of_descriptors() -> io::Error {
    os_error(libc::EMFILE)
}

/// The log's lines, without their times; of a request's line only the event.
fn told(log: &LogBuffer) -> Vec<Value> {
    let mut lines = log.lines();
    for line in &mut lines {
        line.as_object_mut().unwrap().remove("time").expect("a time");
        if line["event"] == "request" {
            *line = json!({"event": "request"});
        }
    }
    lines
}

fn paused(number: i32) -> Value {
    json!({"event": "accept-paused", "reason": os_error(number).to_string()})
}

fn resumed(number: i32) -> Value {
    json!({"event": "accept-resumed", "reason": os_error(number).to_string()})
}

fn request() -> Value {
    json!({"event": "request"})
}

const GET_INFO: &str = "GET /info HTTP/1.1\r\nHost: x\r\n\r\n";

#[skuld::test]
async fn out_of_descriptors_waits_for_room() {
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    let held = proxy.arrivals.connect();
    proxy.arrivals.fail(out_of_descriptors());
    let second = proxy.arrivals.connect();
    // The second call has failed at once, and a proxy that does not wait has made its third.
    proxy.accepting(2).await;
    proxy.arrivals.set_flag();
    drop(held);
    let raw = proxy::exchange(second, GET_INFO).await;
    assert_eq!(proxy::Reply::parse(&raw).status, 403);
    assert_eq!(proxy.arrivals.calls()[..3], [false, false, true]);
    assert_eq!(
        told(&proxy.log),
        [paused(libc::EMFILE), resumed(libc::EMFILE), request()]
    );
}

#[skuld::test]
async fn out_of_descriptors_waits_for_any_connection() {
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    let held = proxy.arrivals.connect();
    // The server's loop has taken the connection and waits for the next.
    proxy.accepting(2).await;

    // Another loop, with no connection of its own.
    let (queue, arrivals) = listener();
    let other = tokio::spawn(accept_each(queue, proxy.open.clone(), |_| async {}));
    arrivals.fail(out_of_descriptors());
    let called = async |count| {
        while arrivals.calls().len() < count {
            assert!(!other.is_finished(), "the loop has ended");
            tokio::task::yield_now().await;
        }
    };
    called(1).await;
    arrivals.set_flag();
    drop(held);
    called(2).await;
    assert_eq!(arrivals.calls(), [false, true]);
}

/// Another process can end a shortage of the whole machine, so no connection of the proxy's has to end first, or be open.
#[skuld::test]
async fn a_shortage_of_the_machine_passes() {
    tokio::time::pause();
    for (number, one_is_open) in [
        (libc::ENOMEM, true),
        (libc::ENFILE, true),
        (libc::ENOBUFS, true),
        (libc::ENOMEM, false),
        (libc::ENFILE, false),
        (libc::ENOBUFS, false),
    ] {
        let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
        let start = tokio::time::Instant::now();
        let _held = one_is_open.then(|| proxy.arrivals.connect());
        proxy.arrivals.fail(os_error(number));
        let raw = proxy::exchange(proxy.arrivals.connect(), GET_INFO).await;
        assert_eq!(proxy::Reply::parse(&raw).status, 403);
        // Long before the held connection is cut off for sending nothing.
        assert_eq!(start.elapsed().as_secs(), 1, "{number}, {one_is_open}");
    }
}

/// One line when a listener stops accepting, however often it tries, and one when it goes on.
#[skuld::test]
async fn a_shortage_is_told_at_its_start_and_its_end() {
    tokio::time::pause();
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    for _ in 0..3 {
        proxy.arrivals.fail(os_error(libc::ENOMEM));
    }
    assert_eq!(proxy.ask(GET_INFO).await.status, 403);
    // The next shortage is told again.
    proxy.arrivals.fail(os_error(libc::ENFILE));
    assert_eq!(proxy.ask(GET_INFO).await.status, 403);
    assert_eq!(
        told(&proxy.log),
        [
            paused(libc::ENOMEM),
            resumed(libc::ENOMEM),
            request(),
            paused(libc::ENFILE),
            resumed(libc::ENFILE),
            request(),
        ]
    );
}

/// The listeners of one process share a shortage: it is told when the first meets it and when the last is past it.
#[skuld::test]
async fn the_health_listener_shares_the_shortage() {
    tokio::time::pause();
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    let (queue, askers) = listener();
    let pong = Answer::Reply {
        status: 200,
        headers: vec![],
        chunks: vec![],
    };
    let docker = Arc::new(FakeDocker::new([(Method::HEAD, "/_ping", pong)]));
    tokio::spawn(answer(queue, proxy.open.clone(), docker, Duration::from_secs(10)));

    proxy.arrivals.fail(os_error(libc::ENOMEM));
    askers.fail(os_error(libc::ENOMEM));
    let mut line = String::new();
    askers.connect().read_to_string(&mut line).await.unwrap();
    assert_eq!(line, "ok\n");
    // The clients' listener has accepted nothing since.
    assert_eq!(told(&proxy.log), [paused(libc::ENOMEM)]);

    assert_eq!(proxy.ask(GET_INFO).await.status, 403);
    assert_eq!(
        told(&proxy.log),
        [paused(libc::ENOMEM), resumed(libc::ENOMEM), request()]
    );
}

/// The connection that ended while `accept` was waiting has made room.
#[skuld::test]
async fn out_of_descriptors_after_one_has_ended() {
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    // Its reply ends the connection, while the loop waits in its second call.
    assert_eq!(proxy.ask(GET_INFO).await.status, 403);
    proxy.arrivals.fail(out_of_descriptors());
    assert_eq!(proxy.ask(GET_INFO).await.status, 403);
}

/// Nothing of the proxy's own can make room, but a raised limit can.
#[skuld::test]
async fn out_of_descriptors_with_none_open_waits() {
    tokio::time::pause();
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    let start = tokio::time::Instant::now();
    proxy.arrivals.fail(out_of_descriptors());
    assert_eq!(proxy.ask(GET_INFO).await.status, 403);
    assert_eq!(start.elapsed().as_secs(), 1);
    assert_eq!(
        told(&proxy.log),
        [paused(libc::EMFILE), resumed(libc::EMFILE), request()]
    );
}

/// The log names what stops the listener now, not what stopped it first.
#[skuld::test]
async fn another_error_during_a_pause_is_told() {
    tokio::time::pause();
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    for number in [libc::ENOMEM, libc::EIO, libc::EIO] {
        proxy.arrivals.fail(os_error(number));
    }
    assert_eq!(proxy.ask(GET_INFO).await.status, 403);
    assert_eq!(
        told(&proxy.log),
        [paused(libc::ENOMEM), paused(libc::EIO), resumed(libc::EIO), request()]
    );
}

/// Two listeners that wait for different reasons do not take turns in the log.
#[skuld::test]
async fn different_errors_of_two_listeners_are_told_once() {
    tokio::time::pause();
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    let (queue, others) = listener();
    tokio::spawn(accept_each(queue, proxy.open.clone(), |_| async {}));
    for _ in 0..3 {
        proxy.arrivals.fail(os_error(libc::ENOMEM));
        others.fail(os_error(libc::ENFILE));
    }
    assert_eq!(proxy.ask(GET_INFO).await.status, 403);
    let lines = told(&proxy.log);
    let pauses = lines.iter().filter(|line| line["event"] == "accept-paused");
    assert_eq!(pauses.count(), 2, "{lines:?}");
}

#[skuld::test]
async fn a_broken_listener_ends_the_proxy() {
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    proxy.arrivals.fail(os_error(libc::EBADF));
    match proxy.ended.await.unwrap() {
        ServeError::Accept(error) => assert_eq!(error.raw_os_error(), Some(libc::EBADF)),
        other => panic!("{other:?}"),
    }
}
