//! Which requests a rule matches, and how the values are sent.

use docker_guard::docker::DockerRequest;
use docker_guard::engine::{Body, ClientRequest};
use docker_guard::policy::{KeepTree, Policy};
use docker_guard::request::Query;
use hyper::Method;
use hyper::body::Bytes;
use serde_json::{Value, json};

use super::fake_docker::FakeDocker;
use super::{decision, get, outcome_alone, policy, post, request, sent};

#[skuld::test]
async fn forwards_a_literal_rule() {
    let docker = FakeDocker::new([]);
    let forward = decision(&policy("- GET /version"), &docker, &get("/version"))
        .await
        .unwrap();
    assert_eq!(forward.rule, 0);
    assert_eq!(
        forward.request,
        DockerRequest {
            method: Method::GET,
            target: "/version".into(),
            body: None
        }
    );
    assert_eq!(forward.keep, None);
    assert_eq!(docker.received(), []);
}

#[skuld::test]
async fn method_list() {
    let both = policy("- {method: [GET, HEAD], path: /_ping}");
    assert_eq!(outcome_alone(&both, &get("/_ping")).await, sent("/_ping"));
    assert_eq!(
        outcome_alone(&both, &request(Method::HEAD, "/_ping")).await,
        sent("/_ping")
    );
    assert_eq!(outcome_alone(&both, &post("/_ping")).await, Err(403));
    let one = policy("- GET /_ping");
    assert_eq!(outcome_alone(&one, &request(Method::HEAD, "/_ping")).await, Err(403));
}

#[skuld::test]
async fn first_match_wins() {
    let policy = policy(
        r#"
- GET /info
- {method: GET, path: "/{name}", params: {name: {wildcard: "*"}}, reply: {keep: {Id: true}}}
- GET /version
"#,
    );
    let forward = decision(&policy, &FakeDocker::new([]), &get("/version")).await.unwrap();
    assert_eq!(forward.rule, 1);
    let keep = KeepTree::Fields([("Id".to_owned(), KeepTree::All)].into());
    assert_eq!(forward.keep.as_deref(), Some(&keep));
}

#[skuld::test]
async fn param_text_matchers() {
    let with = |matcher: &str| {
        policy(&format!(
            "- {{method: GET, path: '/containers/{{id}}/json', params: {{id: {matcher}}}}}"
        ))
    };
    let cases = [
        ("web", "web", sent("/containers/web/json")),
        ("web", "web2", Err(403)),
        ("{regex: 'ss-[0-9]+'}", "ss-12", sent("/containers/ss-12/json")),
        ("{regex: 'ss-[0-9]+'}", "ss-12x", Err(403)),
        ("{wildcard: 'a*b'}", "a%20b", sent("/containers/a%20b/json")),
        ("{wildcard: 'a*b'}", "a@b", sent("/containers/a%40b/json")),
        ("{wildcard: 'a*b'}", "a@c", Err(403)),
    ];
    for (matcher, id, expected) in cases {
        let request = get(&format!("/containers/{id}/json"));
        assert_eq!(
            outcome_alone(&with(matcher), &request).await,
            expected,
            "{matcher} {id}"
        );
    }
    let any = with("{wildcard: '*'}");
    for path in ["/containers/json", "/containers/a/b/json", "/containers/a/json/b"] {
        assert_eq!(outcome_alone(&any, &get(path)).await, Err(403), "{path}");
    }
}

#[skuld::test]
async fn reserved_characters_stay_inside_their_value() {
    let policy = policy(
        r#"
- {method: GET, path: "/containers/{id}/json", params: {id: {wildcard: "*"}}}
- {method: POST, path: /commit, query: {comment: {wildcard: "*"}}}
- {method: POST, path: /tag, query: {"a&b=c#d e": {wildcard: "*"}}}
"#,
    );
    assert_eq!(
        outcome_alone(&policy, &get("/containers/a&b/json")).await,
        sent("/containers/a%26b/json")
    );
    let target = outcome_alone(&policy, &post("/commit?comment=a%26signal%3DSIGKILL%23x%2By"))
        .await
        .unwrap();
    assert_eq!(target, "/commit?comment=a%26signal%3DSIGKILL%23x%2By");
    let query = Query::parse(target.split_once('?').map(|(_, query)| query)).unwrap();
    assert_eq!(query.pairs(), [("comment".into(), "a&signal=SIGKILL#x+y".into())]);
    // A name too. The `+` shows that it is written again, not copied.
    assert_eq!(
        outcome_alone(&policy, &post("/tag?a%26b%3Dc%23d+e=x")).await,
        sent("/tag?a%26b%3Dc%23d%20e=x")
    );
}

#[skuld::test]
async fn literal_segments_are_encoded() {
    let policy = policy("- {method: GET, path: '/a b/x%y'}");
    // `%y` is no escape, and a policy path is not decoded.
    assert_eq!(outcome_alone(&policy, &get("/a%20b/x%25y")).await, sent("/a%20b/x%25y"));
    assert_eq!(outcome_alone(&policy, &get("/a%20b/x%2525y")).await, Err(403));
}

#[skuld::test]
async fn multi_segment_param() {
    let images = policy(r#"- {method: GET, path: "/images/{name...}/json", params: {name: {wildcard: "library/*"}}}"#);
    for name in ["library/nginx", "library/a/b/c"] {
        let target = format!("/images/{name}/json");
        assert_eq!(outcome_alone(&images, &get(&target)).await, sent(&target));
    }
    assert_eq!(
        outcome_alone(&images, &get("/images/library/a@b/json")).await,
        sent("/images/library/a%40b/json")
    );
    for path in ["/images/nginx/json", "/images/json", "/images/library/nginx"] {
        assert_eq!(outcome_alone(&images, &get(path)).await, Err(403), "{path}");
    }
}

/// A document can hold a `/` as `\u002f`, which the path of a request cannot.
#[skuld::test]
async fn a_document_cannot_change_the_path() {
    let policy = policy(
        r#"
- {method: GET, path: "/one/{doc}/json", params: {doc: {json-schema: {type: string}}}}
- {method: GET, path: "/many/{doc...}", params: {doc: {json-schema: {type: string}}}}
"#,
    );
    let cases = [
        (r#"/one/"a%20b"/json"#, sent("/one/%22a%20b%22/json")),
        (r#"/one/"\u0061"/json"#, sent("/one/%22a%22/json")),
        (r#"/one/"x\u002fy"/json"#, Err(403)),
        (r#"/many/"x/y""#, sent("/many/%22x/y%22")),
        (r#"/many/"x\u002f..\u002f..\u002fy""#, Err(403)),
        (r#"/many/"x\u002f\u002fy""#, Err(403)),
    ];
    for (path, expected) in cases {
        assert_eq!(outcome_alone(&policy, &get(path)).await, expected, "{path}");
    }
}

#[skuld::test]
async fn query_rules() {
    let policy = policy(
        r#"
- method: GET
  path: /logs
  query:
    tail: {regex: "[0-9]+"}
    since: {wildcard: "*", required: false}
"#,
    );
    let cases = [
        ("?tail=5", sent("/logs?tail=5")),
        ("?since=a&tail=5", sent("/logs?tail=5&since=a")),
        ("?tail=5&since=", sent("/logs?tail=5&since=")),
        ("", Err(403)),
        ("?since=a", Err(403)),
        ("?tail=x", Err(403)),
        ("?tail=5&follow=1", Err(403)),
        ("?tail=5&Tail=5", Err(403)),
        ("?tail=5&tail=5", Err(403)),
        ("?tail=5&since=a&since=a", Err(403)),
    ];
    for (query, expected) in cases {
        assert_eq!(
            outcome_alone(&policy, &get(&format!("/logs{query}"))).await,
            expected,
            "{query}"
        );
    }
    // Every parameter optional, and none sent.
    let optional = super::policy("- {method: GET, path: /logs, query: {tail: {literal: '5', required: false}}}");
    assert_eq!(outcome_alone(&optional, &get("/logs")).await, sent("/logs"));
}

#[skuld::test]
async fn query_document() {
    let policy =
        policy("- {method: GET, path: /events, query: {filters: {json-schema: {const: {type: {container: true}}}}}}");
    let canonical = sent("/events?filters=%7B%22type%22%3A%7B%22container%22%3Atrue%7D%7D");
    let cases = [
        (r#"{"type":{"container":true}}"#, canonical.clone()),
        (r#" { "type" : { "container" : true } } "#, canonical),
        (r#"{"type":{"image":true}}"#, Err(403)),
        ("{type}", Err(403)),
        ("", Err(403)),
        (r#"{"type":{"container":true},"Type":1}"#, Err(403)),
    ];
    for (filters, expected) in cases {
        let request = get(&format!("/events?filters={}", docker_guard::request::encode(filters)));
        assert_eq!(outcome_alone(&policy, &request).await, expected, "{filters}");
    }
}

fn create(body: Body) -> ClientRequest {
    ClientRequest {
        body,
        ..post("/create")
    }
}

/// The body sent to Docker, or the status of the refusal.
async fn body_outcome(policy: &Policy, body: Body) -> Result<Option<Bytes>, u16> {
    let docker = FakeDocker::new([]);
    let decision = decision(policy, &docker, &create(body)).await;
    assert_eq!(docker.received(), []);
    decision
        .map(|forward| forward.request.body)
        .map_err(|refusal| refusal.status.as_u16())
}

#[skuld::test]
async fn body_rules() {
    let with = |required: &str| {
        policy(&format!(
            r#"
- method: POST
  path: /create
  body:
    {required}
    json-schema:
      type: object
      additionalProperties: true
      required: [Image]
      properties: {{Image: {{const: web}}}}
"#
        ))
    };
    let required = with("");
    let optional = with("required: false");
    let none = policy("- POST /create");
    let good = json!({"Image": "web", "Env": ["A=b"], "Size": 1.5});

    let bytes = Some(Bytes::from(serde_json::to_vec(&good).unwrap()));
    for policy in [&required, &optional] {
        assert_eq!(body_outcome(policy, Body::Json(good.clone())).await, Ok(bytes.clone()));
        let refused: [Value; 4] = [
            json!({"Image": "other"}),
            json!({}),
            json!({"Image": "web", "image": "other"}),
            Value::Null,
        ];
        for document in refused {
            assert_eq!(
                body_outcome(policy, Body::Json(document.clone())).await,
                Err(403),
                "{document}"
            );
        }
        assert_eq!(body_outcome(policy, Body::NotJson).await, Err(403));
    }
    assert_eq!(body_outcome(&required, Body::None).await, Err(403));
    assert_eq!(body_outcome(&optional, Body::None).await, Ok(None));

    assert_eq!(body_outcome(&none, Body::None).await, Ok(None));
    assert_eq!(body_outcome(&none, Body::Json(good)).await, Err(403));
    assert_eq!(body_outcome(&none, Body::NotJson).await, Err(403));
}
