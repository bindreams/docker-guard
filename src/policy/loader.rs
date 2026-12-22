//! A [`Policy`] from the YAML of its file. Every mapping is read through [`mapping`] and every string through
//! [`string`], which hold what is refused anywhere in a file.

use std::sync::Arc;

use hyper::Method;
use serde_json::Value as Json;
use yaml_serde::Value;

use super::{
    BodyRule, ContainerMatcher, DockerAddr, KeepTree, ListenAddr, LoadError, LoadErrorKind, Matcher, PathTemplate,
    Place, Policy, QueryParam, Rule, Schema, SchemaError, Segment, TextMatcher, yaml,
};

impl Policy {
    /// Reads the text of a policy file. Every key the file holds is known and every value has the form its key asks:
    /// anything else is an error. The top level may hold `x-` keys besides, which are not read.
    pub fn parse(yaml: &str) -> Result<Policy, LoadError> {
        let document = yaml::read(yaml).map_err(|source| {
            let position = source.location();
            LoadError {
                at: Place::Yaml {
                    line: position.as_ref().map(|position| position.line()),
                    column: position.as_ref().map(|position| position.column()),
                },
                kind: LoadErrorKind::Yaml(source),
            }
        })?;
        policy(&document)
    }
}

/// The key path of `name` in the mapping at `at`.
fn child(at: &str, name: &str) -> String {
    if at.is_empty() {
        name.to_owned()
    } else {
        format!("{at}.{name}")
    }
}

/// The key path of the element `index` of the list at `at`.
fn element(at: &str, index: impl std::fmt::Display) -> String {
    format!("{at}[{index}]")
}

fn fault(at: &str, kind: LoadErrorKind) -> LoadError {
    LoadError {
        at: Place::Key(at.to_owned()),
        kind,
    }
}

fn unknown_key(at: &str, key: &str) -> LoadError {
    fault(at, LoadErrorKind::UnknownKey { key: key.to_owned() })
}

/// The entries of the mapping at `at`, in the file's order.
fn mapping<'a>(value: &'a Value, at: &str) -> Result<Vec<(&'a str, &'a Value)>, LoadError> {
    let Value::Mapping(entries) = value else {
        return Err(fault(at, LoadErrorKind::NotAMapping));
    };
    entries
        .iter()
        .map(|(key, value)| {
            let Value::String(key) = key else {
                return Err(fault(at, LoadErrorKind::NonStringKey));
            };
            if key == "<<" {
                return Err(fault(at, LoadErrorKind::MergeKey));
            }
            check_substitution(key, at)?;
            Ok((key.as_str(), value))
        })
        .collect()
}

fn string<'a>(value: &'a Value, at: &str) -> Result<&'a str, LoadError> {
    match value {
        Value::String(text) => check_substitution(text, at).map(|()| text.as_str()),
        Value::Bool(_) | Value::Number(_) => Err(fault(at, LoadErrorKind::Unquoted)),
        _ => Err(fault(at, LoadErrorKind::NotAString)),
    }
}

/// Refuses a `${`: a policy that loaded with one would mean something else once `${NAME}` is built.
fn check_substitution(text: &str, at: &str) -> Result<(), LoadError> {
    if text.contains("${") {
        let feature = "`${NAME}` substitution";
        return Err(fault(at, LoadErrorKind::NotBuilt { feature }));
    }
    Ok(())
}

fn boolean(value: &Value, at: &str) -> Result<bool, LoadError> {
    match value {
        Value::Bool(value) => Ok(*value),
        _ => Err(fault(at, LoadErrorKind::NotABool)),
    }
}

fn list<'a>(value: &'a Value, at: &str) -> Result<&'a [Value], LoadError> {
    match value {
        Value::Sequence(elements) => Ok(elements),
        _ => Err(fault(at, LoadErrorKind::NotAList)),
    }
}

/// The string at `at`, read as a `T`.
fn parsed<T: std::str::FromStr<Err = LoadErrorKind>>(value: &Value, at: &str) -> Result<T, LoadError> {
    string(value, at)?.parse().map_err(|kind| fault(at, kind))
}

fn policy(document: &Value) -> Result<Policy, LoadError> {
    let (mut listen, mut docker, mut min_api_version, mut rules) = (None, None, None, None);
    for (key, value) in mapping(document, "")? {
        match key {
            "listen" => listen = Some(parsed::<ListenAddr>(value, key)?),
            "docker" => docker = Some(parsed::<DockerAddr>(value, key)?),
            "min-api-version" => {
                let version = string(value, key)?.parse();
                min_api_version = Some(version.map_err(|source| fault(key, LoadErrorKind::Version(source)))?);
            }
            "allow" => {
                let elements = list(value, key)?.iter().enumerate();
                let read = elements.map(|(index, value)| rule(value, &element(key, index)));
                rules = Some(read.collect::<Result<_, _>>()?);
            }
            _ if key.starts_with("x-") => {}
            _ => return Err(unknown_key("", key)),
        }
    }
    Ok(Policy {
        listen: listen.ok_or_else(|| fault("listen", LoadErrorKind::Missing))?,
        docker: docker.unwrap_or_default(),
        min_api_version,
        rules: rules.ok_or_else(|| fault("allow", LoadErrorKind::Missing))?,
    })
}

fn rule(value: &Value, at: &str) -> Result<Rule, LoadError> {
    match value {
        Value::String(_) => short_rule(string(value, at)?).map_err(|kind| fault(at, kind)),
        Value::Mapping(_) => full_rule(mapping(value, at)?, at),
        _ => Err(fault(at, LoadErrorKind::NotARule)),
    }
}

/// A rule written as `METHOD /path`.
fn short_rule(text: &str) -> Result<Rule, LoadErrorKind> {
    let mut words = text.split_whitespace();
    let (Some(first), Some(second), None) = (words.next(), words.next(), words.next()) else {
        return Err(LoadErrorKind::BadShortRule);
    };
    let methods = vec![method(first)?];
    let path: PathTemplate = second.parse()?;
    if !path
        .segments()
        .iter()
        .all(|segment| matches!(segment, Segment::Literal(_)))
    {
        return Err(LoadErrorKind::BadShortRule);
    }
    Ok(Rule {
        methods,
        path,
        params: Vec::new(),
        query: Vec::new(),
        body: None,
        keep: None,
    })
}

fn full_rule(entries: Vec<(&str, &Value)>, at: &str) -> Result<Rule, LoadError> {
    let (mut methods_read, mut path, mut params, mut query, mut body_rule, mut keep) =
        (None, None, Vec::new(), Vec::new(), None, None);
    for (key, value) in entries {
        let at_key = child(at, key);
        match key {
            "method" => methods_read = Some(methods(value, &at_key)?),
            "path" => path = Some(parsed::<PathTemplate>(value, &at_key)?),
            "params" => {
                for (name, value) in mapping(value, &at_key)? {
                    params.push((name.to_owned(), matcher(value, &child(&at_key, name), None)?));
                }
            }
            "query" => {
                for (name, value) in mapping(value, &at_key)? {
                    query.push(query_param(name, value, &child(&at_key, name))?);
                }
            }
            "body" => body_rule = Some(body(value, &at_key)?),
            "reply" => keep = Some(reply(value, &at_key)?),
            "headers" => {
                let feature = "`headers`";
                return Err(fault(&at_key, LoadErrorKind::NotBuilt { feature }));
            }
            _ => return Err(unknown_key(at, key)),
        }
    }
    let methods = methods_read.ok_or_else(|| fault(&child(at, "method"), LoadErrorKind::Missing))?;
    let path = path.ok_or_else(|| fault(&child(at, "path"), LoadErrorKind::Missing))?;
    check_params(&path, &params, &child(at, "params"))?;
    Ok(Rule {
        methods,
        path,
        params,
        query,
        body: body_rule,
        keep,
    })
}

/// Every placeholder of `path` has its matcher in `params` and every entry names a placeholder.
fn check_params(path: &PathTemplate, params: &[(String, Matcher)], at: &str) -> Result<(), LoadError> {
    let mut placeholders: Vec<(&str, bool)> = path
        .segments()
        .iter()
        .filter_map(|segment| match segment {
            Segment::Literal(_) => None,
            Segment::One(name) => Some((name.as_str(), false)),
            Segment::Many(name) => Some((name.as_str(), true)),
        })
        .collect();
    for (name, matcher) in params {
        let index = placeholders.iter().position(|(placeholder, _)| placeholder == name);
        let Some(index) = index else {
            return Err(fault(&child(at, name), LoadErrorKind::UnusedParam));
        };
        let (_, many) = placeholders.remove(index);
        if many && matches!(matcher, Matcher::Container(_)) {
            return Err(fault(&child(at, name), LoadErrorKind::ContainerOnMultiSegment));
        }
    }
    match placeholders.first() {
        Some((name, _)) => Err(fault(&child(at, name), LoadErrorKind::Missing)),
        None => Ok(()),
    }
}

/// One method or a list of them.
fn methods(value: &Value, at: &str) -> Result<Vec<Method>, LoadError> {
    let Value::Sequence(elements) = value else {
        let one = method(string(value, at)?).map_err(|kind| fault(at, kind))?;
        return Ok(vec![one]);
    };
    let mut methods = Vec::new();
    for (index, value) in elements.iter().enumerate() {
        let at = element(at, index);
        let one = method(string(value, &at)?).map_err(|kind| fault(&at, kind))?;
        if methods.contains(&one) {
            return Err(fault(&at, LoadErrorKind::RepeatedMethod));
        }
        methods.push(one);
    }
    if methods.is_empty() {
        return Err(fault(at, LoadErrorKind::NoMethod));
    }
    Ok(methods)
}

/// A method is matched with regard to case, so `get` would name one no client sends.
fn method(text: &str) -> Result<Method, LoadErrorKind> {
    if !text.bytes().all(|byte| byte.is_ascii_uppercase()) {
        return Err(LoadErrorKind::BadMethod);
    }
    Method::from_bytes(text.as_bytes()).map_err(|_| LoadErrorKind::BadMethod)
}

/// The one family a matcher names and what it says there. A string is short for `literal`. Where `required` is legal,
/// it is taken from beside the family.
fn family<'a>(value: &'a Value, at: &str, mut required: Option<&mut bool>) -> Result<(&'a str, &'a Value), LoadError> {
    let entries = match value {
        Value::String(_) => return Ok(("literal", value)),
        Value::Mapping(_) => mapping(value, at)?,
        Value::Bool(_) | Value::Number(_) => return Err(fault(at, LoadErrorKind::Unquoted)),
        _ => return Err(fault(at, LoadErrorKind::NotAMatcher)),
    };
    let mut found = None;
    for (key, value) in entries {
        match (key, &mut required) {
            ("required", Some(required)) => **required = boolean(value, at)?,
            ("required", None) => return Err(unknown_key(at, key)),
            _ if found.replace((key, value)).is_some() => return Err(fault(at, LoadErrorKind::NotAMatcher)),
            _ => {}
        }
    }
    found.ok_or_else(|| fault(at, LoadErrorKind::NotAMatcher))
}

/// A matcher of the text family.
fn text_matcher(family: &str, value: &Value, at: &str) -> Result<TextMatcher, LoadError> {
    let written = string(value, at)?;
    let compiled = match family {
        "literal" => return Ok(TextMatcher::Literal(written.to_owned())),
        "regex" => TextMatcher::regex(written),
        "wildcard" => TextMatcher::wildcard(written),
        _ => return Err(unknown_key(at, family)),
    };
    compiled.map_err(|source| fault(at, LoadErrorKind::Regex(Box::new(source))))
}

fn matcher(value: &Value, at: &str, required: Option<&mut bool>) -> Result<Matcher, LoadError> {
    let (family, value) = family(value, at, required)?;
    let not_built = |feature| Err(fault(at, LoadErrorKind::NotBuilt { feature }));
    match family {
        "json-schema" => Ok(Matcher::Document(schema(value, &child(at, family))?)),
        "container" => Ok(Matcher::Container(container(value, at)?)),
        "network" => not_built("the `network` matcher"),
        "image" => not_built("the `image` matcher"),
        "exec" => not_built("the `exec` matcher"),
        _ => text_matcher(family, value, at).map(Matcher::Text),
    }
}

/// What `container:` holds. `at` is the matcher's place.
fn container(value: &Value, at: &str) -> Result<ContainerMatcher, LoadError> {
    let mut labels = None;
    for (key, value) in mapping(value, at)? {
        if key != "labels" {
            return Err(unknown_key(at, key));
        }
        let at = child(&child(at, "container"), key);
        let read = mapping(value, &at)?.into_iter().map(|(name, value)| {
            let at = child(&at, name);
            let (family, value) = family(value, &at, None)?;
            // Nothing is forwarded for a label, so only its text can be asked about.
            if matches!(family, "json-schema" | "container" | "network" | "image" | "exec") {
                return Err(fault(&at, LoadErrorKind::NotText));
            }
            Ok((name.to_owned(), text_matcher(family, value, &at)?))
        });
        labels = Some(read.collect::<Result<_, LoadError>>()?);
    }
    // Left out, it would let every container through.
    let labels = labels.ok_or_else(|| fault(at, LoadErrorKind::Lacks { key: "labels" }))?;
    Ok(ContainerMatcher { labels })
}

fn query_param(name: &str, value: &Value, at: &str) -> Result<QueryParam, LoadError> {
    let mut required = true;
    let matcher = matcher(value, at, Some(&mut required))?;
    Ok(QueryParam {
        name: name.to_owned(),
        matcher,
        required,
    })
}

fn body(value: &Value, at: &str) -> Result<BodyRule, LoadError> {
    let (mut compiled, mut required) = (None, true);
    for (key, value) in mapping(value, at)? {
        match key {
            "json-schema" => compiled = Some(schema(value, &child(at, key))?),
            "required" => required = boolean(value, &child(at, key))?,
            _ => return Err(unknown_key(at, key)),
        }
    }
    let schema = compiled.ok_or_else(|| fault(at, LoadErrorKind::Lacks { key: "json-schema" }))?;
    Ok(BodyRule { schema, required })
}

fn reply(value: &Value, at: &str) -> Result<Arc<KeepTree>, LoadError> {
    let mut keep = None;
    for (key, value) in mapping(value, at)? {
        if key != "keep" {
            return Err(unknown_key(at, key));
        }
        keep = Some(fields(value, &child(at, key))?);
    }
    let keep = keep.ok_or_else(|| fault(at, LoadErrorKind::Lacks { key: "keep" }))?;
    Ok(Arc::new(keep))
}

/// A mapping of field names, each to `true` or to a mapping of its own.
fn fields(value: &Value, at: &str) -> Result<KeepTree, LoadError> {
    let read = mapping(value, at)?.into_iter().map(|(name, value)| {
        let at = child(at, name);
        let tree = match value {
            Value::Bool(true) => KeepTree::All,
            Value::Mapping(_) => fields(value, &at)?,
            _ => return Err(fault(&at, LoadErrorKind::NotAKeepValue)),
        };
        Ok((name.to_owned(), tree))
    });
    Ok(KeepTree::Fields(read.collect::<Result<_, LoadError>>()?))
}

fn schema(value: &Value, at: &str) -> Result<Schema, LoadError> {
    let document = json(value, at)?;
    Schema::compile(&document).map_err(|error| {
        let at = follow(at, &document, pointer(&error));
        fault(&at, LoadErrorKind::Schema(error))
    })
}

/// The JSON value a YAML value writes.
fn json(value: &Value, at: &str) -> Result<Json, LoadError> {
    Ok(match value {
        Value::Null => Json::Null,
        Value::Bool(value) => Json::Bool(*value),
        Value::Number(number) => {
            let integer = number
                .as_u64()
                .map(Json::from)
                .or_else(|| number.as_i64().map(Json::from));
            let float = || number.as_f64().and_then(serde_json::Number::from_f64).map(Json::Number);
            integer
                .or_else(float)
                .ok_or_else(|| fault(at, LoadErrorKind::NotFinite))?
        }
        Value::String(_) => Json::String(string(value, at)?.to_owned()),
        Value::Sequence(elements) => {
            let elements = elements.iter().enumerate();
            let read = elements.map(|(index, value)| json(value, &element(at, index)));
            Json::Array(read.collect::<Result<_, _>>()?)
        }
        Value::Mapping(_) => {
            let entries = mapping(value, at)?.into_iter();
            let read = entries.map(|(key, value)| Ok((key.to_owned(), json(value, &child(at, key))?)));
            Json::Object(read.collect::<Result<_, LoadError>>()?)
        }
        Value::Tagged(_) => return Err(fault(at, LoadErrorKind::Tagged)),
    })
}

/// The JSON pointer of the place in the schema that `error` is about.
fn pointer(error: &SchemaError) -> &str {
    use SchemaError::*;
    match error {
        NotASchema { at }
        | UnknownKeyword { at, .. }
        | NotBuilt { at }
        | OpenObject { at }
        | OpenArray { at }
        | TwoSpellings { at, .. }
        | UntypedKeyword { at, .. }
        | UnanchoredPattern { at, .. }
        | UnsupportedPattern { at, .. }
        | Ref { at, .. }
        | RefCycle { at, .. } => at.as_str(),
        Validator(error) => error.instance_path().as_str(),
    }
}

/// `at` followed by the steps `pointer` takes through `document`, written as a key path.
fn follow(at: &str, document: &Json, pointer: &str) -> String {
    let mut path = at.to_owned();
    let mut reached = Some(document);
    for step in pointer.split('/').skip(1) {
        let name = step.replace("~1", "/").replace("~0", "~");
        reached = match reached {
            Some(Json::Array(elements)) => {
                path = element(&path, &name);
                name.parse().ok().and_then(|index: usize| elements.get(index))
            }
            other => {
                path = child(&path, &name);
                other.and_then(|value| value.get(&name))
            }
        };
    }
    path
}

#[cfg(test)]
#[path = "loader_tests.rs"]
mod loader_tests;
