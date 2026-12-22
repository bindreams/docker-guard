//! Containers of the machine's Docker, and a proxy in front of it.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::net::SocketAddr;
use std::sync::Arc;

use docker_guard::accept::Connections;
use docker_guard::docker::SocketDocker;
use docker_guard::log::Log;
use docker_guard::policy::Policy;
use docker_guard::server::{Limits, serve};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;

#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/fake_docker.rs"]
mod fake_docker;
#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/listener.rs"]
mod listener;
#[allow(dead_code, reason = "shared with tests that use more of it")]
#[path = "../support/proxy.rs"]
mod proxy;

pub use proxy::{Reply, TRAEFIK};

/// alpine 3.23.8. `docker run` pulls it.
const IMAGE: &str = "alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";

pub fn random() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

/// The output of a `docker` command, which must succeed.
pub async fn docker(arguments: &[&str]) -> String {
    let output = Command::new("docker").args(arguments).output().await;
    let output = output.expect("these tests need the `docker` command");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "docker {arguments:?}: {stderr}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A container that is removed when this is dropped. Not `--rm`: its exit code is read after it has ended.
pub struct Container {
    pub name: String,
    pub id: String,
}

impl Container {
    /// Runs `script` in a new container.
    pub async fn run(options: &[&str], script: &str) -> Container {
        let mut container = Container {
            name: format!("docker-guard-test-{}", random()),
            id: String::new(),
        };
        let first = ["run", "--detach", "--network", "none", "--name", &container.name];
        let arguments = [&first, options, &[IMAGE, "sh", "-c", script]].concat();
        container.id = docker(&arguments).await;
        container
    }

    pub async fn sleeping(options: &[&str]) -> Container {
        Container::run(options, "sleep infinity").await
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let removed = std::process::Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.name])
            .output();
        if !removed.is_ok_and(|output| output.status.success()) {
            eprintln!("could not remove the container {}", self.name);
        }
    }
}

/// Starts a proxy with this policy in front of the machine's Docker.
pub async fn start(policy: &str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve(
        listener,
        Connections::default(),
        Arc::new(Policy::parse(policy).unwrap()),
        Arc::new(SocketDocker::new("/var/run/docker.sock")),
        Limits::default(),
        Log::new(std::io::sink()),
    ));
    address
}

pub async fn ask(proxy: SocketAddr, method: &str, target: &str) -> Reply {
    let client = TcpStream::connect(proxy).await.unwrap();
    let request = format!("{method} {target} HTTP/1.1\r\nHost: x\r\n\r\n");
    Reply::parse(&proxy::exchange(client, request).await)
}
