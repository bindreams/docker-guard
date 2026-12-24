//! The built binary, and a Docker whose side of each connection the test plays by hand.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::process::{Child, ChildStdout, Command};

#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/fake_docker.rs"]
mod fake_docker;
#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/listener.rs"]
mod listener;
#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/proxy.rs"]
mod proxy;

pub use proxy::Reply;

pub const GET_VERSION: &str = "GET /version HTTP/1.1\r\nHost: x\r\n\r\n";
pub const GET_EVENTS: &str = "GET /events HTTP/1.1\r\nHost: x\r\n\r\n";

/// Writes `policy.yaml` into `dir`: Docker is at `docker.sock` there.
pub fn write_policy(dir: &Path, listen: &str) -> PathBuf {
    let text = format!(
        r#"
listen: tcp://{listen}
docker: unix://{}
allow:
  - GET /version
  - GET /events
  - method: POST
    path: /containers/create
    body:
      json-schema:
        type: object
        additionalProperties: false
        properties:
          Image: {{ type: string }}
"#,
        docker_socket(dir).display()
    );
    let file = dir.join("policy.yaml");
    std::fs::write(&file, text).expect("write the policy");
    file
}

pub fn docker_socket(dir: &Path) -> PathBuf {
    dir.join("docker.sock")
}

pub fn command(name: &str, policy: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_docker-guard"));
    command.arg(name).arg("--policy").arg(policy).kill_on_drop(true);
    command
}

// serve ================================================================================================================

/// A proxy that has written its `listening` line.
pub struct Serve {
    pub child: Child,
    pub address: SocketAddr,
    /// Kept open: the proxy ends when it cannot write its log.
    stdout: BufReader<ChildStdout>,
}

impl Serve {
    /// With Docker at `docker.sock` in `dir`, whether anything listens there or not.
    pub async fn start(dir: &Path) -> Serve {
        Serve::run(command("serve", &write_policy(dir, "127.0.0.1:0"))).await
    }

    pub async fn run(mut command: Command) -> Serve {
        let mut child = command.stdout(Stdio::piped()).spawn().expect("the binary runs");
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).await.unwrap();
        assert_ne!(line, "", "it ended without a line; its errors are above");
        let line: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(line["event"], "listening", "{line}");
        assert!(line["time"].is_string(), "{line}");
        assert_eq!(line.as_object().unwrap().len(), 3, "{line}");
        let address = line["address"].as_str().unwrap().parse().unwrap();
        Serve { child, address, stdout }
    }

    /// The next line of the log.
    pub async fn line(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).await.unwrap();
        assert_ne!(line, "", "it ended without a line");
        serde_json::from_str(&line).unwrap()
    }

    pub async fn connect(&self, request: &str) -> TcpStream {
        let mut client = TcpStream::connect(self.address).await.unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        client
    }

    pub async fn ask(&self, request: &str) -> Reply {
        let client = TcpStream::connect(self.address).await.unwrap();
        Reply::parse(&proxy::exchange(client, request).await)
    }

    pub async fn signal(&mut self, name: &str) -> ExitStatus {
        let pid = self.child.id().expect("it runs");
        let mut kill = Command::new("sh");
        kill.arg("-c").arg(format!("kill -{name} {pid}"));
        assert!(kill.status().await.unwrap().success());
        self.child.wait().await.unwrap()
    }
}

/// The exit code and the errors of a `serve` that must end without writing a line.
pub async fn refused(mut command: Command) -> (Option<i32>, String) {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary runs");
    let mut line = String::new();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    stdout.read_line(&mut line).await.unwrap();
    assert_eq!(line, "", "it started");
    let output = child.wait_with_output().await.unwrap();
    (output.status.code(), String::from_utf8(output.stderr).unwrap())
}

// Docker ===============================================================================================================

pub struct Docker(UnixListener);

/// A request that reached Docker.
pub struct Asked {
    /// Up to the empty line, which is not in it.
    pub head: String,
    pub body: String,
    pub stream: UnixStream,
}

impl Docker {
    pub fn listen(dir: &Path) -> Docker {
        Docker(UnixListener::bind(docker_socket(dir)).unwrap())
    }

    pub async fn next(&self) -> Asked {
        let (mut stream, _) = self.0.accept().await.unwrap();
        let mut read = Vec::new();
        let head_end = loop {
            if let Some(end) = read.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break end;
            }
            assert_ne!(stream.read_buf(&mut read).await.unwrap(), 0, "ended after {read:?}");
        };
        let mut body = read.split_off(head_end + 4);
        let head = String::from_utf8(read[..head_end].to_vec()).unwrap();
        let length = head.lines().find_map(|line| line.strip_prefix("content-length: "));
        let length = length.map_or(0, |length| length.parse().unwrap());
        while body.len() < length {
            assert_ne!(stream.read_buf(&mut body).await.unwrap(), 0, "ended after {body:?}");
        }
        Asked {
            head,
            body: String::from_utf8(body).unwrap(),
            stream,
        }
    }

    /// [`Docker::next`], for a request that must arrive before `asker` completes.
    pub async fn asked_by<T: std::fmt::Debug>(&self, asker: &mut (impl Future<Output = T> + Unpin)) -> Asked {
        tokio::select! {
            asked = self.next() => asked,
            ended = asker => panic!("Docker was not asked: {ended:?}"),
        }
    }

    /// Answers every request with `reply` until aborted.
    pub fn answer_all(self, reply: &'static str) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                self.next().await.reply(reply).await;
            }
        })
    }
}

pub const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

impl Asked {
    pub async fn reply(mut self, reply: &str) {
        self.stream.write_all(reply.as_bytes()).await.unwrap();
    }
}
