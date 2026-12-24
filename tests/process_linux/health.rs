use std::io::Write as _;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener as StdListener};
use std::path::Path;
use std::process::Stdio;

use skuld::temp_dir;
use tokio::process::Command;

use super::program::{Docker, OK, Serve, command, docker_socket, refused, write_policy};

/// The exit code and the line of a `health`.
async fn outcome(mut health: Command) -> (Option<i32>, String) {
    let output = health.output().await.expect("the binary runs");
    let mut line = String::from_utf8(output.stdout).unwrap();
    assert_eq!(line.pop(), Some('\n'), "{line:?}");
    assert!(!line.contains('\n'), "{line:?}");
    (output.status.code(), line)
}

async fn health(policy: &Path) -> (Option<i32>, String) {
    outcome(command("health", policy)).await
}

#[skuld::test]
async fn health_exit_codes(#[fixture(temp_dir)] dir: &Path) {
    let policy = write_policy(dir, "127.0.0.1:0");
    let not_running = format!("no proxy is running for {}", policy.display());
    assert_eq!(health(&policy).await, (Some(2), not_running.clone()));

    let mut proxy = Serve::start(dir).await;
    let (code, line) = health(&policy).await;
    assert_eq!(code, Some(1), "{line}");
    let socket = docker_socket(dir);
    assert!(
        line.starts_with("error: ") && line.contains(socket.to_str().unwrap()),
        "{line}"
    );
    assert!(line.contains("No such file or directory"), "{line}");

    let docker = Docker::listen(dir).answer_all(OK);
    assert_eq!(health(&policy).await, (Some(0), "ok".to_owned()));
    // The listener is dropped before the task's end is seen.
    docker.abort();
    assert!(docker.await.unwrap_err().is_cancelled());

    std::fs::remove_file(&socket).unwrap();
    let docker = Docker::listen(dir).answer_all("HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(
        health(&policy).await,
        (Some(1), "error: Docker answered 500".to_owned())
    );
    docker.abort();

    proxy.signal("KILL").await;
    assert_eq!(health(&policy).await, (Some(2), not_running));
}

#[skuld::test]
async fn health_when_docker_does_not_answer(#[fixture(temp_dir)] dir: &Path) {
    let _proxy = Serve::start(dir).await;
    let docker = Docker::listen(dir);
    let policy = dir.join("policy.yaml");
    let mut health = Box::pin(health(&policy));
    let asked = docker.asked_by(&mut health).await;
    assert_eq!(asked.head, "HEAD /_ping HTTP/1.1\r\nhost: docker");
    let (code, line) = health.await;
    assert_eq!((code, line.as_str()), (Some(1), "error: no answer within 10s"));
}

/// Listens in the proxy's place.
fn listen_for_health(policy: &Path) -> StdListener {
    let name = format!("docker-guard/health/{}", policy.display());
    StdListener::bind_addr(&SocketAddr::from_abstract_name(name).unwrap()).unwrap()
}

#[skuld::test]
async fn health_bound(#[fixture(temp_dir)] dir: &Path) {
    let policy = write_policy(dir, "127.0.0.1:0");
    let _listener = listen_for_health(&policy);
    assert_eq!(
        health(&policy).await,
        (Some(1), "the proxy did not answer within 12 s".to_owned())
    );
}

#[skuld::test]
async fn health_when_the_proxy_closes(#[fixture(temp_dir)] dir: &Path) {
    let policy = write_policy(dir, "127.0.0.1:0");
    let listener = listen_for_health(&policy);
    let closing = std::thread::spawn(move || drop(listener.accept().unwrap()));
    let (code, line) = health(&policy).await;
    assert_eq!(code, Some(1), "{line}");
    assert_eq!(line, "the proxy closed the connection without an answer");
    closing.join().unwrap();
}

/// Something else holds the health socket's name.
#[skuld::test]
async fn health_when_the_answer_is_none_of_the_proxys(#[fixture(temp_dir)] dir: &Path) {
    let policy = write_policy(dir, "127.0.0.1:0");
    let listener = listen_for_health(&policy);
    let answering = std::thread::spawn(move || listener.accept().unwrap().0.write_all(b"hello\n").unwrap());
    assert_eq!(
        health(&policy).await,
        (
            Some(1),
            r#"the proxy's answer is neither `ok` nor an error: "hello""#.to_owned()
        )
    );
    answering.join().unwrap();
}

#[skuld::test]
async fn health_asks_do_not_queue(#[fixture(temp_dir)] dir: &Path) {
    let _proxy = Serve::start(dir).await;
    let docker = Docker::listen(dir);
    let policy = dir.join("policy.yaml");
    let mut both = Box::pin(async { tokio::join!(health(&policy), health(&policy)) });
    let first = docker.asked_by(&mut both).await;
    let second = docker.asked_by(&mut both).await;
    first.reply(OK).await;
    second.reply(OK).await;
    let ok = (Some(0), "ok".to_owned());
    assert_eq!(both.await, (ok.clone(), ok));
}

#[skuld::test]
async fn health_names(#[fixture(temp_dir)] dir: &Path) {
    write_policy(dir, "127.0.0.1:0");
    let relative = |name| {
        let mut command = command(name, Path::new("policy.yaml"));
        command.current_dir(dir);
        command
    };
    let _proxy = Serve::run(relative("serve")).await;
    let _docker = Docker::listen(dir).answer_all(OK);
    let ok = (Some(0), "ok".to_owned());
    assert_eq!(outcome(relative("health")).await, ok);
    assert_eq!(health(&dir.join("policy.yaml")).await, ok);

    let deep = dir.join("d".repeat(107));
    std::fs::create_dir(&deep).unwrap();
    let long = deep.join("policy.yaml");
    std::fs::copy(dir.join("policy.yaml"), &long).unwrap();
    let (code, stderr) = refused(command("serve", &long)).await;
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("the limit is 107"), "{stderr}");
    let (code, line) = health(&long).await;
    assert_eq!(code, Some(1), "{line}");
    assert!(line.contains("the limit is 107"), "{line}");
}

#[skuld::test]
async fn a_second_proxy_for_the_same_file(#[fixture(temp_dir)] dir: &Path) {
    let _first = Serve::start(dir).await;
    let _docker = Docker::listen(dir).answer_all(OK);
    let policy = dir.join("policy.yaml");
    let (code, stderr) = refused(command("serve", &policy)).await;
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("another proxy is running for this policy file"),
        "{stderr}"
    );
    assert_eq!(health(&policy).await, (Some(0), "ok".to_owned()));
}

/// `/dev/full` fails every write.
#[skuld::test]
async fn a_log_that_cannot_be_written(#[fixture(temp_dir)] dir: &Path) {
    let policy = write_policy(dir, "127.0.0.1:0");
    let full = std::fs::File::options().write(true).open("/dev/full").unwrap();
    let mut serve = command("serve", &policy);
    let serve = serve.stdout(full).stderr(Stdio::piped()).spawn().unwrap();
    let serving = async { while !health(&policy).await.1.starts_with("error: ") {} };
    let output = tokio::select! {
        output = serve.wait_with_output() => output.unwrap(),
        () = serving => panic!("it serves"),
    };
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("cannot write the log"), "{stderr}");
}
