use std::path::Path;

use skuld::temp_dir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;

use super::program::{
    Asked, Docker, GET_EVENTS, GET_VERSION, OK, Serve, command, docker_socket, refused, write_policy,
};

const JSON: &str = r#"{"Image":"a"}"#;

#[skuld::test]
async fn sends_only_its_own_headers(#[fixture(temp_dir)] dir: &Path) {
    let proxy = Serve::start(dir).await;
    let docker = Docker::listen(dir);
    let post = "POST /containers/create HTTP/1.1\r\nHost: x\r\nUser-Agent: test\r\nAccept: */*\r\nX-Registry-Auth: a\r\n\
                Content-Type: application/json; charset=utf-8\r\n";
    for request in [
        format!("{post}Content-Length: 13\r\n\r\n{JSON}"),
        format!("{post}Transfer-Encoding: chunked\r\n\r\n5\r\n{{\"Ima\r\n8\r\nge\":\"a\"}}\r\n0\r\n\r\n"),
    ] {
        let mut asker = Box::pin(async { proxy.ask(&request).await.status });
        let asked = docker.asked_by(&mut asker).await;
        let mut head: Vec<_> = asked.head.split("\r\n").collect();
        head[1..].sort_unstable();
        assert_eq!(
            head,
            [
                "POST /containers/create HTTP/1.1",
                "content-length: 13",
                "content-type: application/json",
                "host: docker",
            ],
            "{request}"
        );
        assert_eq!(asked.body, JSON);
        asked.reply(OK).await;
        assert_eq!(asker.await, 200);
    }
}

/// Review Focus 2.
#[skuld::test]
async fn docker_away_and_back(#[fixture(temp_dir)] dir: &Path) {
    let proxy = Serve::start(dir).await;
    let away = proxy.ask(GET_VERSION).await;
    assert_eq!(away.status, 502);
    assert!(away.body.contains("docker.sock"), "{}", away.body);
    for _ in 0..2 {
        let docker = Docker::listen(dir).answer_all("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nback");
        let reply = proxy.ask(GET_VERSION).await;
        assert_eq!((reply.status, reply.body.as_str()), (200, "back"));
        docker.abort();
        assert!(docker.await.unwrap_err().is_cancelled());
        assert_eq!(proxy.ask(GET_VERSION).await.status, 502);
        std::fs::remove_file(docker_socket(dir)).unwrap();
    }
}

/// An answer that is not HTTP, and one that ends early.
#[skuld::test]
async fn docker_breaks_off(#[fixture(temp_dir)] dir: &Path) {
    let proxy = Serve::start(dir).await;
    let docker = Docker::listen(dir).answer_all("not HTTP\r\n\r\n");
    let reply = proxy.ask(GET_VERSION).await;
    assert_eq!(reply.status, 502);
    assert!(
        reply.body.contains("unreadable answer: the connection failed: "),
        "{}",
        reply.body
    );
    docker.abort();
    assert!(docker.await.unwrap_err().is_cancelled());

    std::fs::remove_file(docker_socket(dir)).unwrap();
    let _docker = Docker::listen(dir).answer_all("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nfirst\r\n");
    let reply = proxy.ask(GET_VERSION).await;
    assert_eq!((reply.status, reply.body.as_str(), reply.whole), (200, "first", false));
}

/// An events stream that is open through the proxy: the client's side and Docker's.
async fn open_stream(dir: &Path, proxy: &Serve) -> (TcpStream, Asked) {
    let docker = Docker::listen(dir);
    let mut client = proxy.connect(GET_EVENTS).await;
    let mut read = Vec::new();
    let mut asked = {
        let mut early = Box::pin(client.read_buf(&mut read));
        docker.asked_by(&mut early).await
    };
    let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nfirst\r\n";
    asked.stream.write_all(head.as_bytes()).await.unwrap();
    while !String::from_utf8_lossy(&read).contains("first") {
        assert_ne!(client.read_buf(&mut read).await.unwrap(), 0, "ended after {read:?}");
    }
    (client, asked)
}

/// Review Focus 1.
#[skuld::test]
async fn closing_a_stream_closes_dockers_connection(#[fixture(temp_dir)] dir: &Path) {
    let proxy = Serve::start(dir).await;
    let (client, mut asked) = open_stream(dir, &proxy).await;
    drop(client);
    assert_eq!(asked.stream.read(&mut [0]).await.unwrap(), 0);
}

/// Review Focus 4.
#[skuld::test]
async fn sigterm_ends_it(#[fixture(temp_dir)] dir: &Path) {
    let mut proxy = Serve::start(dir).await;
    let _stream = open_stream(dir, &proxy).await;
    assert_eq!(proxy.signal("TERM").await.code(), Some(0));

    let mut proxy = Serve::start(dir).await;
    assert_eq!(proxy.signal("TERM").await.code(), Some(0));
}

/// Review Focus 4.
#[skuld::test]
async fn sigint_ends_it(#[fixture(temp_dir)] dir: &Path) {
    let mut proxy = Serve::start(dir).await;
    let _stream = open_stream(dir, &proxy).await;
    assert_eq!(proxy.signal("INT").await.code(), Some(0));
}

/// The built binary, out of file descriptors for real.
#[skuld::test]
async fn out_of_descriptors_is_logged(#[fixture(temp_dir)] dir: &Path) {
    let mut limited = Command::new("sh");
    // Room for the proxy's own descriptors and some connections.
    limited
        .arg("-c")
        .arg(r#"ulimit -n 32 && exec "$0" serve --policy "$1""#);
    limited.arg(env!("CARGO_BIN_EXE_docker-guard"));
    limited.arg(write_policy(dir, "127.0.0.1:0")).kill_on_drop(true);
    let mut proxy = Serve::run(limited).await;
    let mut held = Vec::new();
    // Each costs the proxy a descriptor. Those past its limit wait in the listener's queue. Each begins a head, so that
    // the log tells of it when it leaves.
    for _ in 0..32 {
        held.push(proxy.connect("G").await);
    }
    let paused = proxy.line().await;
    assert_eq!(paused["event"], "accept-paused", "{paused}");
    assert_eq!(paused["reason"], "Too many open files (os error 24)", "{paused}");
    drop(held);
    let mut next = proxy.line().await;
    while next["event"] == "connection" {
        next = proxy.line().await;
    }
    assert_eq!(next["event"], "accept-resumed", "{next}");
}

#[skuld::test]
async fn address_in_use(#[fixture(temp_dir)] dir: &Path) {
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = holder.local_addr().unwrap().to_string();
    let (code, stderr) = refused(command("serve", &write_policy(dir, &address))).await;
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains(&address), "{stderr}");
    assert!(stderr.contains("Address already in use"), "{stderr}");
}

#[skuld::test]
async fn refuses_to_start_on_a_bad_policy(#[fixture(temp_dir)] dir: &Path) {
    let file = write_policy(dir, "127.0.0.1:0");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        text.replace("- GET /events", "- { method: GET, path: //events }"),
    )
    .unwrap();
    let (code, stderr) = refused(command("serve", &file)).await;
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("allow[1].path"), "{stderr}");
}
