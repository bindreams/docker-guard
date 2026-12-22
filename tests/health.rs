//! The running proxy's answer to the `health` command.

use std::sync::Arc;
use std::time::Duration;

use docker_guard::accept::Connections;
use docker_guard::health::answer;
use hyper::Method;
use tokio::io::{AsyncReadExt, DuplexStream};

#[path = "support/clock.rs"]
mod clock;
#[path = "support/fake_docker.rs"]
mod fake_docker;
#[allow(dead_code, reason = "the server's tests use the rest")]
#[path = "support/listener.rs"]
mod listener;

use clock::paused;
use fake_docker::{Answer, FakeDocker};
use listener::{Arrivals, listener};

const OWN_CALL: Duration = Duration::from_secs(10);

/// The proxy's side, with these answers to its pings.
fn start(pings: impl IntoIterator<Item = Answer>) -> (Arrivals, Arc<FakeDocker>) {
    let (queue, arrivals) = listener();
    let pings = pings.into_iter().map(|answer| (Method::HEAD, "/_ping", answer));
    let docker = Arc::new(FakeDocker::new(pings));
    tokio::spawn(answer(queue, Connections::default(), Arc::clone(&docker), OWN_CALL));
    (arrivals, docker)
}

fn ping(status: u16) -> Answer {
    Answer::Reply {
        status,
        headers: vec![],
        chunks: vec![],
    }
}

async fn read(mut asker: DuplexStream) -> String {
    let mut text = String::new();
    asker.read_to_string(&mut text).await.unwrap();
    text
}

#[skuld::test]
async fn answers() {
    for (ping, expected) in [
        (ping(200), "ok\n"),
        (ping(500), "error: Docker answered 500\n"),
        (
            Answer::Unreachable,
            "error: cannot connect to /fake/docker.sock: connection refused\n",
        ),
    ] {
        let (arrivals, docker) = start([ping]);
        // Twice: the proxy goes on answering.
        for _ in 0..2 {
            assert_eq!(read(arrivals.connect()).await, expected);
        }
        assert_eq!(docker.received().len(), 2);
    }
}

#[skuld::test(runtime = paused)]
async fn answers_when_docker_does_not() {
    let (never, dropped) = Answer::never();
    let (arrivals, _docker) = start([never]);
    assert_eq!(read(arrivals.connect()).await, "error: no answer within 10s\n");
    dropped.await;
}

#[skuld::test]
async fn askers_do_not_queue() {
    let (held, end_of_reply, _dropped) = Answer::open(200, vec![]);
    let (arrivals, docker) = start([held, ping(200)]);
    let mut first = arrivals.connect();
    let asked = async {
        while docker.received().is_empty() {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        _ = first.read_u8() => panic!("answered before Docker had"),
        () = asked => {}
    }
    assert_eq!(read(arrivals.connect()).await, "ok\n");
    tokio::select! {
        biased;
        _ = first.read_u8() => panic!("answered before Docker had"),
        () = std::future::ready(()) => {}
    }
    drop(end_of_reply);
    assert_eq!(read(first).await, "ok\n");
}

/// An asker that leaves ends nothing but its own connection.
#[skuld::test]
async fn an_asker_that_has_gone() {
    let (arrivals, _docker) = start([ping(200)]);
    drop(arrivals.connect());
    assert_eq!(read(arrivals.connect()).await, "ok\n");
}

fn main() {
    skuld::run_all();
}
