use super::*;
use crate::policy::{LoadErrorKind, Matcher, Place, Rule, SchemaError, Segment, TextMatcher};
use hyper::Method;

/// The rules of the Traefik policy (design 8.1) and of Postern's container create (design 8.3), with `x1` for each
/// `${...}`. Each load-error case changes one place of it.
const BASE: &str = r#"listen: tcp://0.0.0.0:2375
min-api-version: "1.40"
x-ours: &ours
  container:
    labels:
      postern.managed: "true"
      postern.instance: "x1"
allow:
  - method: [GET, HEAD]
    path: /_ping
  - GET /version
  - method: GET
    path: /events
    query:
      filters: { json-schema: { const: { type: { container: true } } } }
  - method: GET
    path: /containers/json
    query:
      all: "1"
  - method: GET
    path: /containers/{id}/json
    params:
      id: { wildcard: "*" }
    reply:
      keep:
        Id: true
        Name: true
        State: { Status: true, Health: { Status: true } }
        Config: { Labels: true }
        HostConfig: { NetworkMode: true }
        NetworkSettings: true
  - method: POST
    path: /containers/{id}/start
    params: { id: *ours }
  - method: POST
    path: /containers/create
    query:
      name: { regex: "ss-[0-9a-f]{24}" }
    body:
      json-schema:
        type: object
        additionalProperties: false
        required: [Image, Env, Labels, HostConfig]
        properties:
          Image: { const: "x1" }
          Env:
            type: array
            minItems: 1
            maxItems: 1
            items: { type: string, pattern: "^SS_CONFIG=[A-Za-z0-9+/=]+$" }
          Labels: { const: { postern.managed: "true", postern.instance: "x1" } }
          HostConfig: { const: { NetworkMode: none } }
"#;

/// [`BASE`] with `from`, which it holds once, replaced by `to`.
#[track_caller]
fn changed(from: &str, to: &str) -> String {
    assert_eq!(BASE.matches(from).count(), 1, "{from:?} must be in the base once");
    BASE.replacen(from, to, 1)
}

#[track_caller]
fn loaded(yaml: &str) -> Policy {
    Policy::parse(yaml).unwrap_or_else(|error| panic!("{error}\n{yaml}"))
}

#[track_caller]
fn refusal(yaml: &str) -> LoadError {
    match Policy::parse(yaml) {
        Ok(_) => panic!("loaded:\n{yaml}"),
        Err(error) => error,
    }
}

/// Asserts that `yaml` does not load, for the reason `kind`, at the key path `at`.
macro_rules! refuses {
    ($yaml:expr, $at:expr, $kind:pat $(if $guard:expr)?) => {{
        let yaml: String = $yaml;
        let error = refusal(&yaml);
        assert_eq!(error.at, Place::Key(String::from($at)), "{error:?}\n{yaml}");
        assert!(matches!(&error.kind, $kind $(if $guard)?), "{error:?}\n{yaml}");
    }};
}

/// A policy whose only rule is `rule`, a YAML mapping in flow form or a string.
fn one_rule(rule: &str) -> String {
    format!("listen: tcp://0.0.0.0:2375\nallow:\n  - {rule}\n")
}

/// The matcher of the rule's first placeholder.
fn first_param(rule: &Rule) -> &Matcher {
    let matcher = rule.path.segments().iter().find_map(|segment| match segment {
        Segment::Literal(_) => None,
        Segment::One { matcher, .. } | Segment::Many { matcher, .. } => Some(matcher),
    });
    matcher.expect("a placeholder")
}

// What loads =====

#[skuld::test]
fn the_base_loads() {
    let policy = loaded(BASE);
    assert_eq!(policy.rules.len(), 7);
}

#[skuld::test]
fn loads_the_traefik_policy() {
    let policy = loaded(include_str!("../../policies/traefik.yaml"));
    assert_eq!(policy.listen.socket_addr(), "0.0.0.0:2375".parse().unwrap());
    assert_eq!(policy.min_api_version, Some("1.40".parse().unwrap()));
    assert_eq!(policy.rules.len(), 5);

    assert_eq!(policy.rules[0].methods, [Method::GET, Method::HEAD]);
    let written_out = loaded(&one_rule("{method: GET, path: /version}"));
    assert_eq!(policy.rules[1], written_out.rules[0]);

    let inspect = &policy.rules[4];
    let one: Vec<_> = inspect
        .path
        .segments()
        .iter()
        .filter(|segment| matches!(segment, Segment::One { .. }))
        .collect();
    let any = Matcher::Text(TextMatcher::wildcard("*").unwrap());
    assert_eq!(
        one,
        [&Segment::One {
            name: "id".into(),
            matcher: any
        }]
    );
    assert!(inspect.keep.is_some());
}

#[skuld::test]
fn loads_the_signal_policy() {
    let policy = loaded(
        r#"
listen: tcp://0.0.0.0:2375
allow:
  - method: [GET, HEAD]
    path: /_ping
  - method: POST
    path: /containers/gateway-traefik/kill
    query:
      signal: SIGUSR1
"#,
    );
    assert_eq!(policy.rules.len(), 2);
    assert_eq!(policy.min_api_version, None);
    let kill = &policy.rules[1];
    assert_eq!(kill.methods, [Method::POST]);
    assert_eq!(kill.query.len(), 1);
    assert_eq!(kill.query[0].name, "signal");
    assert!(kill.query[0].required);
    assert_eq!(
        kill.query[0].matcher,
        Matcher::Text(TextMatcher::Literal("SIGUSR1".into()))
    );
    assert!(kill.body.is_none() && kill.keep.is_none());
}

#[skuld::test]
fn aliases_work() {
    let yaml = changed(
        "  - method: POST\n    path: /containers/create\n",
        "  - method: POST\n    path: /containers/{id}/stop\n    params: { id: *ours }\n  - method: POST\n    path: \
         /containers/create\n",
    );
    let policy = loaded(&yaml);
    let start = first_param(&policy.rules[5]);
    assert!(
        matches!(start, Matcher::Container(container) if container.labels.len() == 2),
        "{start:?}"
    );
    assert_eq!(start, first_param(&policy.rules[6]));
}

#[skuld::test]
fn short_form_is_literal() {
    let short = loaded(&one_rule("{method: POST, path: /k, query: {signal: SIGUSR1}}"));
    let long = loaded(&one_rule(
        "{method: POST, path: /k, query: {signal: {literal: SIGUSR1}}}",
    ));
    assert_eq!(short, long);
}

#[skuld::test]
fn query_keeps_the_files_order() {
    let policy = loaded(&one_rule("{method: GET, path: /a, query: {t: x, b: y}}"));
    let query: Vec<_> = policy.rules[0].query.iter().map(|param| param.name.as_str()).collect();
    assert_eq!(query, ["t", "b"]);
}

#[skuld::test]
fn required_defaults_to_true() {
    let required = |yaml: &str| {
        let policy = loaded(&one_rule(yaml));
        let rule = &policy.rules[0];
        (rule.query[0].required, rule.body.as_ref().map(|body| body.required))
    };
    let body = "body: {json-schema: {const: 1}}";
    assert_eq!(
        required(&format!("{{method: GET, path: /a, query: {{q: x}}, {body}}}")),
        (true, Some(true))
    );
    assert_eq!(
        required(
            "{method: GET, path: /a, query: {q: {literal: x, required: false}}, \
                  body: {json-schema: {const: 1}, required: false}}"
        ),
        (false, Some(false))
    );
}

#[skuld::test]
fn windows_file() {
    // A mark is followed directly by the first key, as an editor writes it.
    assert!(BASE.starts_with("listen:"));
    let base = loaded(BASE);
    let crlf = BASE.replace('\n', "\r\n");
    assert_eq!(loaded(&crlf), base);
    assert_eq!(loaded(&format!("\u{feff}{BASE}")), base);
    assert_eq!(loaded(&format!("\u{feff}{crlf}")), base);
}

#[skuld::test]
fn empty_allow_loads() {
    assert!(loaded("listen: tcp://0.0.0.0:2375\nallow: []\n").rules.is_empty());
}

#[skuld::test]
fn defaults_and_extensions() {
    let policy = loaded("listen: tcp://[::1]:0\nx-notes: 1\nallow: []\n");
    assert_eq!(policy.docker.path(), std::path::Path::new("/var/run/docker.sock"));
    assert_eq!(policy.listen.socket_addr(), "[::1]:0".parse().unwrap());
    let policy = loaded("listen: tcp://0.0.0.0:1\ndocker: unix:///run/d.sock\nallow: []\n");
    assert_eq!(policy.docker.path(), std::path::Path::new("/run/d.sock"));
    refuses!(
        one_rule("{method: GET, path: /a, x-notes: 1}"),
        "allow[0]",
        LoadErrorKind::UnknownKey { key } if key == "x-notes"
    );
}

#[skuld::test]
fn what_is_written_out_as_open_loads() {
    // Each is narrower than it reads, or says in so many words that it is open.
    loaded(&one_rule("{method: GET, path: /a, reply: {keep: {}}}"));
    loaded(&one_rule("{method: GET, path: /a, reply: {keep: {Config: {}}}}"));
    loaded(&one_rule(
        "{method: GET, path: '/{id}', params: {id: {container: {labels: {}}}}}",
    ));
    loaded(&one_rule("{method: GET, path: /a, query: {}}"));
    loaded(&one_rule(
        "{method: GET, path: '/{id}', params: {id: {json-schema: {const: 1}}}}",
    ));
}

// What does not load =====

#[skuld::test]
fn top_level_errors() {
    refuses!(changed("listen:", "listn:"), "", LoadErrorKind::UnknownKey { key } if key == "listn");
    refuses!(
        changed("min-api-version:", "<<: *nothing\nmin-api-version:").replace("*nothing", "{}"),
        "",
        LoadErrorKind::MergeKey
    );
    refuses!(
        changed("listen: tcp://0.0.0.0:2375\n", ""),
        "listen",
        LoadErrorKind::Missing
    );
    refuses!(
        changed("tcp://0.0.0.0:2375", "unix:///x"),
        "listen",
        LoadErrorKind::NotBuilt {
            feature: "a unix-socket listener"
        }
    );
    refuses!(
        changed("tcp://0.0.0.0:2375", "tcp://host:1"),
        "listen",
        LoadErrorKind::BadListenAddr
    );
    refuses!(
        changed("tcp://0.0.0.0:2375", "0.0.0.0:2375"),
        "listen",
        LoadErrorKind::BadListenAddr
    );
    refuses!(changed("tcp://0.0.0.0:2375", "2375"), "listen", LoadErrorKind::Unquoted);
}

#[skuld::test]
fn docker_and_version_errors() {
    let with = |line: &str| changed("allow:\n", &format!("{line}\nallow:\n"));
    refuses!(with("docker: tcp://1.2.3.4:1"), "docker", LoadErrorKind::BadDockerAddr);
    refuses!(
        with("docker: unix://run/docker.sock"),
        "docker",
        LoadErrorKind::BadDockerAddr
    );
    refuses!(with("docker: unix://"), "docker", LoadErrorKind::BadDockerAddr);
    refuses!(changed("\"1.40\"", "1.40"), "min-api-version", LoadErrorKind::Unquoted);
    refuses!(
        changed("\"1.40\"", "\"1\""),
        "min-api-version",
        LoadErrorKind::Version(_)
    );
}

#[skuld::test]
fn allow_errors() {
    let listen = "listen: tcp://0.0.0.0:2375\n";
    refuses!(listen.into(), "allow", LoadErrorKind::Missing);
    refuses!(format!("{listen}allow: {{}}\n"), "allow", LoadErrorKind::NotAList);
    refuses!(format!("{listen}allow:\n"), "allow", LoadErrorKind::NotAList);
    refuses!(one_rule("1"), "allow[0]", LoadErrorKind::NotARule);
}

#[skuld::test]
fn rule_errors() {
    refuses!(
        changed("    query:\n      all:", "    querry:\n      all:"),
        "allow[3]",
        LoadErrorKind::UnknownKey { key } if key == "querry"
    );
    refuses!(one_rule("{path: /a}"), "allow[0].method", LoadErrorKind::Missing);
    refuses!(one_rule("{method: GET}"), "allow[0].path", LoadErrorKind::Missing);
    refuses!(
        one_rule("{method: get, path: /a}"),
        "allow[0].method",
        LoadErrorKind::BadMethod
    );
    refuses!(
        one_rule("{method: [GET, get], path: /a}"),
        "allow[0].method[1]",
        LoadErrorKind::BadMethod
    );
    refuses!(
        one_rule("{method: [GET, GET], path: /a}"),
        "allow[0].method[1]",
        LoadErrorKind::RepeatedMethod
    );
    refuses!(
        one_rule("{method: [], path: /a}"),
        "allow[0].method",
        LoadErrorKind::NoMethod
    );
    refuses!(
        one_rule("{method: 1, path: /a}"),
        "allow[0].method",
        LoadErrorKind::Unquoted
    );
    refuses!(
        one_rule("{method: [GET, true], path: /a}"),
        "allow[0].method[1]",
        LoadErrorKind::Unquoted
    );
    refuses!(
        one_rule("{method: GET, path: 1}"),
        "allow[0].path",
        LoadErrorKind::Unquoted
    );
    refuses!(
        one_rule("{method: GET, path: /a, query: ~}"),
        "allow[0].query",
        LoadErrorKind::NotAMapping
    );
    refuses!(
        one_rule("{method: GET, path: /a, body: ~}"),
        "allow[0].body",
        LoadErrorKind::NotAMapping
    );
}

#[skuld::test]
fn short_rule_errors() {
    refuses!(one_rule("GET"), "allow[0]", LoadErrorKind::BadShortRule);
    refuses!(one_rule("GET /a /b"), "allow[0]", LoadErrorKind::BadShortRule);
    refuses!(
        one_rule("'GET /containers/{id}/json'"),
        "allow[0]",
        LoadErrorKind::BadShortRule
    );
    refuses!(one_rule("get /x"), "allow[0]", LoadErrorKind::BadMethod);
    refuses!(one_rule("GET x"), "allow[0]", LoadErrorKind::Path(_));
}

#[skuld::test]
fn path_errors() {
    use crate::request::PathError;
    let at = "allow[0].path";
    let rule = |path: &str| one_rule(&format!("{{method: GET, path: '{path}'}}"));
    refuses!(rule("x"), at, LoadErrorKind::Path(PathError::NotAbsolute));
    refuses!(rule("/"), at, LoadErrorKind::Path(PathError::NoSegment));
    refuses!(rule("/a//b"), at, LoadErrorKind::Path(PathError::EmptySegment));
    refuses!(rule("/a/"), at, LoadErrorKind::Path(PathError::EmptySegment));
    refuses!(rule("/a/./b"), at, LoadErrorKind::Path(PathError::DotSegment));
    refuses!(rule("/a/.."), at, LoadErrorKind::Path(PathError::DotSegment));
    refuses!(rule("/v1/a"), at, LoadErrorKind::Path(PathError::BadVersion));
    refuses!(rule("/v1.44/a"), at, LoadErrorKind::VersionPrefix);
    refuses!(rule("/a{b}"), at, LoadErrorKind::Braces);
    refuses!(rule("/{a"), at, LoadErrorKind::Braces);
    refuses!(rule("/a}"), at, LoadErrorKind::Braces);
    refuses!(rule("/{a}{b}"), at, LoadErrorKind::Braces);
    refuses!(rule("/{a}/{a}"), at, LoadErrorKind::RepeatedPlaceholder { name } if name == "a");
    refuses!(rule("/{a...}/{b...}"), at, LoadErrorKind::SecondMultiSegment);
    refuses!(rule("/{}"), at, LoadErrorKind::UnnamedPlaceholder);
    refuses!(rule("/{...}"), at, LoadErrorKind::UnnamedPlaceholder);
}

#[skuld::test]
fn placeholders_and_params_name_each_other() {
    refuses!(
        one_rule("{method: GET, path: '/{id}'}"),
        "allow[0].params.id",
        LoadErrorKind::Missing
    );
    refuses!(
        one_rule("{method: GET, path: /a, params: {x: y}}"),
        "allow[0].params.x",
        LoadErrorKind::UnusedParam
    );
}

#[skuld::test]
fn matcher_errors() {
    let at = "allow[0].params.id";
    let rule = |matcher: &str| one_rule(&format!("{{method: GET, path: '/{{id}}', params: {{id: {matcher}}}}}"));
    refuses!(rule("{}"), at, LoadErrorKind::NotAMatcher);
    refuses!(rule("{literal: a, regex: b}"), at, LoadErrorKind::NotAMatcher);
    refuses!(rule("{glob: a}"), at, LoadErrorKind::UnknownKey { key } if key == "glob");
    refuses!(rule("1"), at, LoadErrorKind::Unquoted);
    refuses!(rule("true"), at, LoadErrorKind::Unquoted);
    refuses!(rule("[a]"), at, LoadErrorKind::NotAMatcher);
    refuses!(rule(""), at, LoadErrorKind::NotAMatcher);
    refuses!(
        rule("{literal: 1}"),
        "allow[0].params.id.literal",
        LoadErrorKind::Unquoted
    );
    refuses!(
        rule("{regex: '('}"),
        "allow[0].params.id.regex",
        LoadErrorKind::Regex(_)
    );
    refuses!(
        rule("{regex: 'a)|(.*'}"),
        "allow[0].params.id.regex",
        LoadErrorKind::Regex(_)
    );
    refuses!(rule("{wildcard: a, required: false}"), at, LoadErrorKind::UnknownKey { key } if key == "required");
    refuses!(
        one_rule("{method: GET, path: /a, query: {q: {literal: a, required: 'false'}}}"),
        "allow[0].query.q.required",
        LoadErrorKind::NotABool
    );
    refuses!(
        one_rule("{method: GET, path: /a, query: {q: {required: false}}}"),
        "allow[0].query.q",
        LoadErrorKind::NotAMatcher
    );
}

#[skuld::test]
fn object_matcher_errors() {
    let at = "allow[0].params.id";
    let rule = |matcher: &str| one_rule(&format!("{{method: GET, path: '/{{id}}', params: {{id: {matcher}}}}}"));
    for feature in ["network", "image", "exec"] {
        refuses!(
            rule(&format!("{{{feature}: {{}}}}")),
            at,
            LoadErrorKind::NotBuilt { feature: named } if named.contains(feature)
        );
    }
    let container = "allow[0].params.id.container";
    refuses!(rule("{container: {name: x}}"), container, LoadErrorKind::UnknownKey { key } if key == "name");
    refuses!(
        rule("{container: {}}"),
        container,
        LoadErrorKind::Lacks { key: "labels" }
    );
    refuses!(rule("{container: x}"), container, LoadErrorKind::NotAMapping);
    let label = "allow[0].params.id.container.labels.a";
    for value in ["{container: {}}", "{json-schema: {}}", "{network: {}}"] {
        refuses!(
            rule(&format!("{{container: {{labels: {{a: {value}}}}}}}")),
            label,
            LoadErrorKind::NotText
        );
    }
    refuses!(rule("{container: {labels: {a: 1}}}"), label, LoadErrorKind::Unquoted);
    refuses!(
        rule("{container: {labels: {a: {literal: 1}}}}"),
        "allow[0].params.id.container.labels.a.literal",
        LoadErrorKind::Unquoted
    );
    refuses!(
        one_rule("{method: GET, path: '/{id...}', params: {id: {container: {labels: {}}}}}"),
        "allow[0].params.id",
        LoadErrorKind::ContainerOnMultiSegment
    );
}

#[skuld::test]
fn body_errors() {
    let rule = |body: &str| one_rule(&format!("{{method: POST, path: /a, body: {body}}}"));
    refuses!(rule("{literal: x}"), "allow[0].body", LoadErrorKind::UnknownKey { key } if key == "literal");
    refuses!(rule("{}"), "allow[0].body", LoadErrorKind::Lacks { key: "json-schema" });
    refuses!(rule("x"), "allow[0].body", LoadErrorKind::NotAMapping);
    refuses!(
        rule("{json-schema: {const: 1}, optional: true}"),
        "allow[0].body",
        LoadErrorKind::UnknownKey { key } if key == "optional"
    );
    refuses!(
        rule("{json-schema: {const: 1}, required: 0}"),
        "allow[0].body.required",
        LoadErrorKind::NotABool
    );
}

/// Each variant of [`SchemaError`], at the place its pointer names.
#[skuld::test]
fn schema_errors() {
    let at = |pointer: &str| format!("allow[0].body.json-schema{pointer}");
    let rule = |schema: &str| one_rule(&format!("{{method: POST, path: /a, body: {{json-schema: {schema}}}}}"));
    macro_rules! schema_refuses {
        ($schema:expr, $pointer:expr, $variant:pat) => {
            refuses!(rule($schema), at($pointer), LoadErrorKind::Schema($variant))
        };
    }
    schema_refuses!(
        "{type: object, additionalProperties: true, properties: {a: 3}}",
        ".properties.a",
        SchemaError::NotASchema { .. }
    );
    schema_refuses!(
        "{allOf: [true, {nope: 1}]}",
        ".allOf[1]",
        SchemaError::UnknownKeyword { .. }
    );
    schema_refuses!("{x-match: y}", "", SchemaError::NotBuilt { .. });
    schema_refuses!("{not: {const: a}}", "", SchemaError::Negation { .. });
    schema_refuses!("{oneOf: [{const: a}]}", "", SchemaError::Negation { .. });
    schema_refuses!("{type: object}", "", SchemaError::OpenObject { .. });
    schema_refuses!("{type: array}", "", SchemaError::OpenArray { .. });
    schema_refuses!("{}", "", SchemaError::ValuesUnsaid { .. });
    schema_refuses!(
        "{type: array, items: true, prefixItems: [true]}",
        "",
        SchemaError::OptionalPrefix { .. }
    );
    schema_refuses!(
        "{type: string, $defs: {a: true}}",
        ".$defs.a",
        SchemaError::UnusedDef { .. }
    );
    schema_refuses!(
        "{type: object, additionalProperties: true, required: [a, A]}",
        "",
        SchemaError::TwoSpellings { .. }
    );
    schema_refuses!("{items: {type: string}}", "", SchemaError::UntypedKeyword { .. });
    schema_refuses!("{type: string, pattern: a}", "", SchemaError::UnanchoredPattern { .. });
    schema_refuses!(
        "{type: string, pattern: '^(?=a)a$'}",
        "",
        SchemaError::UnsupportedPattern { .. }
    );
    schema_refuses!("{$ref: 'other.json#/a'}", "", SchemaError::Ref { .. });
    schema_refuses!(
        "{type: string, $defs: {a: {$ref: '#/$defs/a'}}}",
        ".$defs.a",
        SchemaError::RefCycle { .. }
    );
    schema_refuses!("{type: 5}", ".type", SchemaError::Validator(_));
    // A name that holds a `/` or is a number stays one step of the path.
    schema_refuses!(
        "{type: object, additionalProperties: true, properties: {'a/b~c': {nope: 1}, '1': true}}",
        ".properties.a/b~c",
        SchemaError::UnknownKeyword { .. }
    );
    schema_refuses!(
        "{type: object, additionalProperties: true, properties: {'1': {nope: 1}}}",
        ".properties.1",
        SchemaError::UnknownKeyword { .. }
    );

    refuses!(
        changed("{ const: { type: { container: true } } }", "{ constt: 1 }"),
        "allow[2].query.filters.json-schema",
        LoadErrorKind::Schema(SchemaError::UnknownKeyword { .. })
    );
}

/// What a JSON document cannot say, in a schema.
#[skuld::test]
fn schema_values_that_are_not_json() {
    let rule = |schema: &str| one_rule(&format!("{{method: POST, path: /a, body: {{json-schema: {schema}}}}}"));
    let at = "allow[0].body.json-schema.const";
    refuses!(rule("{const: .nan}"), at, LoadErrorKind::NotFinite);
    refuses!(rule("{const: .inf}"), at, LoadErrorKind::NotFinite);
    refuses!(rule("{const: !x 1}"), at, LoadErrorKind::Tagged);
    refuses!(rule("{const: {1: a}}"), at, LoadErrorKind::NonStringKey);
    refuses!(rule("{const: [{<<: {}}]}"), format!("{at}[0]"), LoadErrorKind::MergeKey);
}

#[skuld::test]
fn features_that_are_not_built() {
    refuses!(
        one_rule("{method: GET, path: /a, headers: {}}"),
        "allow[0].headers",
        LoadErrorKind::NotBuilt { feature: "`headers`" }
    );
    let substitution = "`${NAME}` substitution";
    for (yaml, at) in [
        (
            changed("postern.instance: \"x1\"\nallow", "postern.instance: \"${ID}\"\nallow"),
            "allow[5].params.id.container.labels.postern.instance",
        ),
        (
            changed("Image: { const: \"x1\" }", "Image: { const: \"${I}\" }"),
            "allow[6].body.json-schema.properties.Image.const",
        ),
        (changed("tcp://0.0.0.0:2375", "tcp://${IP}:1"), "listen"),
        (one_rule("GET /a/${X}"), "allow[0]"),
        // In a key it would name something no request holds, and so restrict nothing.
        (
            one_rule("{method: GET, path: /a, reply: {keep: {'${F}': true}}}"),
            "allow[0].reply.keep",
        ),
    ] {
        refuses!(yaml, at, LoadErrorKind::NotBuilt { feature } if *feature == substitution);
    }
}

#[skuld::test]
fn reply_errors() {
    let rule = |reply: &str| one_rule(&format!("{{method: GET, path: /a, reply: {reply}}}"));
    refuses!(rule("{}"), "allow[0].reply", LoadErrorKind::Lacks { key: "keep" });
    refuses!(rule("{keep: {}, drop: {}}"), "allow[0].reply", LoadErrorKind::UnknownKey { key } if key == "drop");
    refuses!(rule("{keep: true}"), "allow[0].reply.keep", LoadErrorKind::NotAMapping);
    refuses!(
        rule("{keep: {Id: false}}"),
        "allow[0].reply.keep.Id",
        LoadErrorKind::NotAKeepValue
    );
    refuses!(
        rule("{keep: {Id: 1}}"),
        "allow[0].reply.keep.Id",
        LoadErrorKind::NotAKeepValue
    );
    refuses!(
        rule("{keep: {a: {b: x}}}"),
        "allow[0].reply.keep.a.b",
        LoadErrorKind::NotAKeepValue
    );
}

#[skuld::test]
fn file_shape_errors() {
    refuses!(String::new(), "", LoadErrorKind::NotAMapping);
    refuses!("# nothing\n".into(), "", LoadErrorKind::NotAMapping);
    refuses!("[]".into(), "", LoadErrorKind::NotAMapping);
    refuses!(
        changed("min-api-version:", "1: a\nmin-api-version:"),
        "",
        LoadErrorKind::NonStringKey
    );
    refuses!(
        one_rule("{method: GET, path: /a, reply: {keep: {true: true}}}"),
        "allow[0].reply.keep",
        LoadErrorKind::NonStringKey
    );
}

/// What the YAML reader refuses names a position in the text, not a key.
#[skuld::test]
fn yaml_errors() {
    #[track_caller]
    fn refused(yaml: &str) -> (Option<usize>, Option<usize>, String) {
        let error = refusal(yaml);
        let LoadErrorKind::Yaml(source) = &error.kind else {
            panic!("{error:?}\n{yaml}");
        };
        let Place::Yaml { line, column } = error.at else {
            panic!("{error:?}\n{yaml}");
        };
        (line, column, source.to_string())
    }

    let (line, column, text) = refused("listen: a\nallow: []\nlisten: b\n");
    assert_eq!((line, column), (Some(3), Some(1)), "{text}");
    assert!(text.contains("\"listen\""), "{text}");
    let (line, column, _) = refused("listen: a\nallow:\n  - method: GET\n    path: /a\n    path: /b\n");
    assert_eq!((line, column), (Some(5), Some(5)));
    let (line, _, _) = refused("allow:\n  - reply: {keep: {Id: true,\n      Id: true}}\n");
    assert_eq!(line, Some(3));
    let (line, _, _) = refused("x-a: !t {k: 1,\n  k: 2}\n");
    assert_eq!(line, Some(2), "in a tagged value");
    for (yaml, second) in [
        ("x-a:\n  1: a\n  b: c\n  1: d\n", 4),
        ("x-a:\n  ~: a\n  b: c\n  ~: d\n", 4),
        ("x-a:\n  true: a\n  true: d\n", 3),
        ("x-a:\n  [k]: a\n  b: c\n  [k]: d\n", 4),
        ("x-a:\n  {k: 1}: a\n  {k: 1}: d\n", 3),
        ("x-a:\n  !t k: a\n  !t k: d\n", 3),
    ] {
        let (line, _, text) = refused(yaml);
        assert_eq!(line, Some(second), "{yaml:?}: {text}");
    }
    // A number and the string of its digits are two keys.
    let error = refusal("x-a: {1: a, '1': b}\n");
    assert_eq!(error.at, Place::Key("listen".into()), "{error:?}");

    let (_, _, text) = refused("listen: tcp://0.0.0.0:1\nallow: []\n---\nallow: []\n");
    assert!(text.contains("more than one document"), "{text}");
    let (line, _, _) = refused("listen: tcp://0.0.0.0:1\nallow:\n\t- GET /a\n");
    assert_eq!(line, Some(3));
}
