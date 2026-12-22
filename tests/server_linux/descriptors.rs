//! Running out of file descriptors. The error numbers are Linux's.

use std::io;

use docker_guard::accept::accept_each;
use docker_guard::server::ServeError;

#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/fake_docker.rs"]
mod fake_docker;
#[path = "../support/listener.rs"]
mod listener;
#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/proxy.rs"]
mod proxy;

use fake_docker::FakeDocker;
use listener::listener;
use proxy::{Proxy, TRAEFIK};

/// `EMFILE`: the process has no file descriptor left.
fn out_of_descriptors() -> io::Error {
    io::Error::from_raw_os_error(24)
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
    // `ENOMEM`, `ENFILE` and `ENOBUFS`.
    for (number, one_is_open) in [
        (12, true),
        (23, true),
        (105, true),
        (12, false),
        (23, false),
        (105, false),
    ] {
        let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
        let start = tokio::time::Instant::now();
        let _held = one_is_open.then(|| proxy.arrivals.connect());
        proxy.arrivals.fail(io::Error::from_raw_os_error(number));
        let raw = proxy::exchange(proxy.arrivals.connect(), GET_INFO).await;
        assert_eq!(proxy::Reply::parse(&raw).status, 403);
        // Long before the held connection is cut off for sending nothing.
        assert_eq!(start.elapsed().as_secs(), 1, "{number}, {one_is_open}");
    }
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

#[skuld::test]
async fn out_of_descriptors_with_none_open_is_fatal() {
    let proxy = Proxy::start(TRAEFIK, FakeDocker::new([]));
    proxy.arrivals.fail(out_of_descriptors());
    match proxy.ended.await.unwrap() {
        ServeError::Accept(error) => assert_eq!(error.raw_os_error(), Some(24)),
        other => panic!("{other:?}"),
    }
}
