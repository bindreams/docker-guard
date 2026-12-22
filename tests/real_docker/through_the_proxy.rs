use std::cell::Cell;
use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;

use super::containers::{Container, TRAEFIK, ask, docker, random, start};

#[skuld::label]
const DOCKER: skuld::Label;

#[skuld::test(labels = [DOCKER])]
async fn lookup_by_label() {
    let run = random();
    let label = format!("docker-guard.test={run}");
    let both = Container::sleeping(&["--label", &label, "--label", "docker-guard.kind=a"]).await;
    let first_only = Container::sleeping(&["--label", &label]).await;
    let proxy = start(&format!(
        r#"
listen: tcp://127.0.0.1:0
allow:
  - method: GET
    path: /containers/{{id}}/json
    params:
      id: {{ container: {{ labels: {{ docker-guard.test: "{run}", docker-guard.kind: a }} }} }}
    reply:
      keep: {{ Id: true }}
"#
    ))
    .await;
    let inspect = async |name: &str| ask(proxy, "GET", &format!("/containers/{name}/json")).await;

    for name in [&both.name, &both.id[..12], &both.id] {
        let reply = inspect(name).await;
        assert_eq!(reply.status, 200, "{name}: {}", reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.body).unwrap(),
            json!({"Id": both.id}),
            "{name}"
        );
    }
    assert_eq!(inspect(&first_only.name).await.status, 403);
    let unknown = format!("docker-guard-test-{}", random());
    let reply = inspect(&unknown).await;
    assert_eq!(reply.status, 404);
    assert!(
        reply.body.contains(&format!("No such container: {unknown}")),
        "{}",
        reply.body
    );
}

#[skuld::test(labels = [DOCKER])]
async fn keep_on_a_real_inspect() {
    let container = Container::sleeping(&["--env", "SECRET=1", "--label", "docker-guard.kind=a"]).await;
    let proxy = start(TRAEFIK).await;
    let reply = ask(proxy, "GET", &format!("/containers/{}/json", container.id)).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(reply.whole);
    if let Some(length) = reply.header("content-length") {
        assert_eq!(length, reply.body.len().to_string());
    }
    assert!(!reply.body.contains("SECRET"), "{}", reply.body);

    let mut document: Value = serde_json::from_str(&reply.body).unwrap();
    let networks = document["NetworkSettings"].take();
    assert!(networks["Networks"]["none"].is_object(), "{networks}");
    assert_eq!(document["State"]["Status"], "running");
    let state = document["State"].take();
    assert!(
        state
            .as_object()
            .unwrap()
            .keys()
            .all(|key| key == "Status" || key == "Health"),
        "{state}"
    );
    assert_eq!(
        document,
        json!({
            "Id": container.id,
            "Name": format!("/{}", container.name),
            "State": null,
            "Config": {"Labels": {"docker-guard.kind": "a"}},
            "HostConfig": {"NetworkMode": "none"},
            "NetworkSettings": null,
        })
    );
}

#[skuld::test(labels = [DOCKER])]
async fn events_arrive() {
    let container = Container::sleeping(&[]).await;
    let proxy = start(TRAEFIK).await;
    let mut client = TcpStream::connect(proxy).await.unwrap();
    let request = "GET /events?filters=%7B%22type%22%3A%7B%22container%22%3Atrue%7D%7D HTTP/1.1\r\nHost: x\r\n\r\n";
    client.write_all(request.as_bytes()).await.unwrap();

    // The head of the reply is no proof that Docker has subscribed the client: one start could be missed.
    let arrived = Cell::new(false);
    let restart = async {
        while !arrived.get() {
            docker(&["restart", "-t", "0", &container.name]).await;
        }
    };
    let read = async {
        let mut lines = BufReader::new(client).lines();
        while !arrived.get() {
            let line = lines.next_line().await.unwrap().expect("the stream is open");
            // The other lines are the head's and the framing of the chunks.
            let event = serde_json::from_str::<Value>(&line).unwrap_or_default();
            arrived.set(event["Action"] == "start" && event["Actor"]["ID"] == container.id.as_str());
        }
    };
    tokio::join!(restart, read);
}

#[skuld::test(labels = [DOCKER])]
async fn kill_reaches_one_container() {
    let script = r#"trap "exit 0" USR1; echo ready; while :; do sleep 1; done"#;
    let (named, other) = (Container::run(&[], script).await, Container::run(&[], script).await);
    // A signal that comes before the trap is set is lost.
    let mut logs = Command::new("docker")
        .args(["logs", "--follow", &named.name])
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut log = BufReader::new(logs.stdout.take().unwrap()).lines();
    assert_eq!(log.next_line().await.unwrap().as_deref(), Some("ready"));

    let proxy = start(&format!(
        r#"
listen: tcp://127.0.0.1:0
allow:
  - method: POST
    path: /containers/{}/kill
    query:
      signal: SIGUSR1
"#,
        named.name
    ))
    .await;
    let kill = async |name: &str| ask(proxy, "POST", &format!("/containers/{name}/kill?signal=SIGUSR1")).await;
    assert_eq!(kill(&other.name).await.status, 403);
    assert_eq!(kill(&named.name).await.status, 204);
    assert_eq!(docker(&["wait", &named.name]).await, "0");
    assert_eq!(
        docker(&["inspect", "--format", "{{.State.Running}}", &other.name]).await,
        "true"
    );
}
