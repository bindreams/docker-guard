use serde_json::{Value, json};

use super::*;

/// A tree written as a policy writes it: `true` is [`KeepTree::All`], a map is [`KeepTree::Fields`].
#[track_caller]
fn tree(written: Value) -> KeepTree {
    match written {
        Value::Bool(true) => KeepTree::All,
        Value::Object(fields) => KeepTree::Fields(fields.into_iter().map(|(name, sub)| (name, tree(sub))).collect()),
        other => panic!("not a keep tree: {other}"),
    }
}

#[skuld::test]
fn keeps_named_fields() {
    // The tree of `policies/traefik.yaml`.
    let keep = tree(json!({
        "Id": true,
        "Name": true,
        "State": {"Status": true, "Health": {"Status": true}},
        "Config": {"Labels": true},
        "HostConfig": {"NetworkMode": true},
        "NetworkSettings": true,
    }));
    let inspect = json!({
        "Id": "4fa6e0f0c6786287e131c3852c58a2e01cc697a68231826813597e4994f1d6e2",
        "Name": "/web",
        "Created": "2026-01-01T00:00:00Z",
        "Args": ["--token=secret"],
        "State": {
            "Status": "running",
            "Running": true,
            "Pid": 4242,
            "Health": {
                "Status": "healthy",
                "FailingStreak": 0,
                "Log": [{"ExitCode": 0, "Output": "secret"}],
            },
        },
        "Config": {
            "Env": ["PASSWORD=secret"],
            "Cmd": ["serve"],
            "Labels": {"traefik.enable": "true", "com.docker.compose.project": "site"},
        },
        "HostConfig": {"Binds": ["/srv/secrets:/secrets:ro"], "NetworkMode": "site_default"},
        "Mounts": [{"Type": "bind", "Source": "/srv/secrets", "Destination": "/secrets"}],
        "NetworkSettings": {
            "Ports": {"80/tcp": null},
            "Networks": {"site_default": {"IPAddress": "172.18.0.2", "Aliases": ["web"]}},
        },
    });

    let kept = json!({
        "Id": "4fa6e0f0c6786287e131c3852c58a2e01cc697a68231826813597e4994f1d6e2",
        "Name": "/web",
        "State": {"Status": "running", "Health": {"Status": "healthy"}},
        "Config": {"Labels": {"traefik.enable": "true", "com.docker.compose.project": "site"}},
        "HostConfig": {"NetworkMode": "site_default"},
        "NetworkSettings": {
            "Ports": {"80/tcp": null},
            "Networks": {"site_default": {"IPAddress": "172.18.0.2", "Aliases": ["web"]}},
        },
    });
    assert_eq!(keep.filter(inspect), Some(kept));
}

#[skuld::test]
fn applies_to_each_array_element() {
    let list = json!([
        {"Id": "a", "Command": "serve --token=secret"},
        {"Id": "b", "Mounts": []},
    ]);
    assert_eq!(
        tree(json!({"Id": true})).filter(list),
        Some(json!([{"Id": "a"}, {"Id": "b"}]))
    );
}

#[skuld::test]
fn drops_what_it_cannot_descend_into() {
    let keep = tree(json!({"Config": {"Labels": true}}));
    for config in [json!("secret"), json!(7), json!(true), json!(null)] {
        assert_eq!(keep.filter(json!({"Config": config})), Some(json!({})), "{config}");
    }
    assert_eq!(keep.filter(json!({"Config": ["secret"]})), Some(json!({"Config": []})));
    assert_eq!(
        keep.filter(json!({"Config": ["secret", {"Labels": {}, "Env": []}, 7]})),
        Some(json!({"Config": [{"Labels": {}}]}))
    );
    // An array inside an array is cut element by element too.
    assert_eq!(
        keep.filter(json!({"Config": [["secret", {"Labels": {}, "Env": []}, 7]]})),
        Some(json!({"Config": [[{"Labels": {}}]]}))
    );
}

#[skuld::test]
fn field_names_with_dots() {
    let keep = tree(json!({"Labels": {"traefik.enable": true}}));
    let value = json!({"Labels": {
        "traefik.enable": "true",
        "traefik.http.routers.web.rule": "Host(`a.example`)",
        "traefik": {"enable": "false"},
    }});
    assert_eq!(keep.filter(value), Some(json!({"Labels": {"traefik.enable": "true"}})));
}

#[skuld::test]
fn scalar_at_the_top_is_dropped() {
    assert_eq!(tree(json!({"Id": true})).filter(json!("OK")), None);
    assert_eq!(KeepTree::All.filter(json!("OK")), Some(json!("OK")));
}
