//! `serve` with the fakes around it, and a client that writes raw bytes.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use docker_guard::accept::Connections;
use docker_guard::log::Log;
use docker_guard::policy::Policy;
use docker_guard::server::{Limits, ServeError, serve};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::task::JoinHandle;

use super::fake_docker::FakeDocker;
use super::listener::{Arrivals, listener};

pub const TRAEFIK: &str = include_str!("../../policies/traefik.yaml");

pub struct Proxy {
    pub arrivals: Arrivals,
    pub docker: Arc<FakeDocker>,
    pub log: LogBuffer,
    pub open: Connections,
    pub ended: JoinHandle<ServeError>,
}

impl Proxy {
    pub fn start(policy: &str, docker: FakeDocker) -> Proxy {
        Proxy::with_limits(policy, docker, Limits::default())
    }

    pub fn with_limits(policy: &str, docker: FakeDocker, limits: Limits) -> Proxy {
        let log = LogBuffer::default();
        Proxy::with_sink(policy, docker, limits, log.clone(), log)
    }

    /// `log` is what `sink` writes to, if anything.
    pub fn with_sink(
        policy: &str,
        docker: FakeDocker,
        limits: Limits,
        sink: impl Write + Send + 'static,
        log: LogBuffer,
    ) -> Proxy {
        let (listener, arrivals) = listener();
        let docker = Arc::new(docker);
        let open = Connections::default();
        let policy = Arc::new(Policy::parse(policy).unwrap());
        let served = serve(
            listener,
            open.clone(),
            policy,
            Arc::clone(&docker),
            limits,
            Log::new(sink),
        );
        Proxy {
            arrivals,
            docker,
            log,
            open,
            ended: tokio::spawn(served),
        }
    }

    /// A connection on which `bytes` were sent.
    pub async fn send(&self, bytes: impl AsRef<[u8]>) -> DuplexStream {
        let mut client = self.arrivals.connect();
        client.write_all(bytes.as_ref()).await.unwrap();
        client
    }

    /// Waits until Docker has received `count` requests, none of which may be refused.
    pub async fn received(&self, count: usize) {
        while self.docker.received().len() < count {
            assert!(!self.ended.is_finished(), "the proxy has ended");
            assert!(!self.log.text().contains(r#""deny""#), "{}", self.log.text());
            tokio::task::yield_now().await;
        }
    }

    /// Waits until `accept` was called `count` times.
    pub async fn accepting(&self, count: usize) {
        while self.arrivals.calls().len() < count {
            assert!(!self.ended.is_finished(), "the proxy has ended");
            tokio::task::yield_now().await;
        }
    }

    /// The reply to `request`, on a connection of its own.
    pub async fn ask(&self, request: impl AsRef<[u8]>) -> Reply {
        Reply::parse(&exchange(self.arrivals.connect(), request).await)
    }
}

/// Everything the proxy sends until it closes the connection. Reads while it writes, so no size of the pipe matters.
pub async fn exchange(client: impl AsyncRead + AsyncWrite, request: impl AsRef<[u8]>) -> Vec<u8> {
    let (mut reader, mut writer) = tokio::io::split(client);
    let mut raw = Vec::new();
    let (_, read) = tokio::join!(
        // Fails when the proxy replies before it has read everything.
        writer.write_all(request.as_ref()),
        reader.read_to_end(&mut raw),
    );
    read.unwrap();
    raw
}

pub struct Reply {
    pub status: u16,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Whether the body has its regular end.
    pub whole: bool,
}

impl Reply {
    pub fn parse(raw: &[u8]) -> Reply {
        let text = std::str::from_utf8(raw).unwrap();
        let (head, body) = text
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("no head: {text:?}"));
        let mut lines = head.split("\r\n");
        let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
        let headers = lines
            .map(|line| line.split_once(": ").unwrap())
            .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
            .collect();
        let mut reply = Reply {
            status,
            headers,
            body: body.to_owned(),
            whole: true,
        };
        if reply.header("transfer-encoding") == Some("chunked") {
            (reply.body, reply.whole) = unchunk(body);
        }
        reply
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let found = self.headers.iter().find(|(found, _)| found == name);
        found.map(|(_, value)| value.as_str())
    }
}

/// The data of a chunked body, and whether its last chunk is there.
fn unchunk(mut rest: &str) -> (String, bool) {
    let mut data = String::new();
    while let Some((size, chunk)) = rest.split_once("\r\n") {
        let size = usize::from_str_radix(size, 16).unwrap();
        if size == 0 {
            return (data, true);
        }
        data.push_str(&chunk[..size]);
        rest = &chunk[size + 2..];
    }
    (data, false)
}

#[derive(Clone, Default)]
pub struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    pub fn lines(&self) -> Vec<Value> {
        let text = self.text();
        assert!(text.is_empty() || text.ends_with('\n'), "{text:?}");
        text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }
}
