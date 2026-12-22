//! The request to Docker, as one rule allows it.

use super::own_calls::{Lookup, OwnCalls};
use super::{Body, ClientRequest, Miss, Parameter, Reason, ValueMiss};
use crate::docker::Docker;
use crate::policy::{BodyRule, ContainerMatcher, Matcher, Rule, Schema, Segment};
use crate::request::{Query, RequestPath, encode, parse_json};

/// The target of a request that passed every check of a rule but its lookups.
pub(super) struct Draft<'a>(Vec<Part<'a>>);

/// A piece of the target.
enum Part<'a> {
    /// Encoded.
    Text(String),
    /// To be replaced by the ID of the container `name` names.
    Container {
        matcher: &'a ContainerMatcher,
        parameter: Parameter,
        name: String,
    },
}

pub(super) enum LookUpOutcome {
    /// Holds the target, without a version.
    Match(String),
    Miss(Miss),
    /// Docker knows no such container. `message` is Docker's.
    NotFound {
        message: String,
    },
}

impl<'a> Draft<'a> {
    /// Checks what can be checked without asking Docker. `path` pairs the segments of the rule's path with the
    /// request's.
    pub(super) fn new(
        rule: &'a Rule,
        path: &[(&'a Segment, &[String])],
        request: &ClientRequest,
    ) -> Result<Draft<'a>, Miss> {
        let mut parts = Vec::new();
        for (segment, values) in path {
            parts.push(Part::Text("/".to_owned()));
            parts.push(path_part(rule, segment, &values.join("/"))?);
        }
        query_parts(rule, &request.query, &mut parts)?;
        check_body(rule.body.as_ref(), &request.body)?;
        Ok(Draft(parts))
    }

    /// Checks the containers, and puts their IDs in the target.
    pub(super) async fn look_up<D: Docker>(self, calls: &mut OwnCalls<'_, D>) -> Result<LookUpOutcome, Reason> {
        let mut target = String::new();
        for part in self.0 {
            match part {
                Part::Text(text) => target.push_str(&text),
                Part::Container {
                    matcher,
                    parameter,
                    name,
                } => match calls.container(&name).await? {
                    Lookup::NotFound { message } => {
                        return Ok(LookUpOutcome::NotFound {
                            message: message.clone(),
                        });
                    }
                    Lookup::Found { id, labels } => {
                        let missed = matcher.labels.iter().find(|(key, value)| {
                            let label = labels.get(key);
                            !label.is_some_and(|label| value.matches(label))
                        });
                        if let Some((key, _)) = missed {
                            let miss = ValueMiss::Label { key: key.clone() };
                            return Ok(LookUpOutcome::Miss(Miss::Value { parameter, miss }));
                        }
                        target.push_str(&encode(id));
                    }
                },
            }
        }
        Ok(LookUpOutcome::Match(target))
    }
}

fn path_part<'a>(rule: &'a Rule, segment: &Segment, value: &str) -> Result<Part<'a>, Miss> {
    let (name, encoded): (_, fn(&str) -> String) = match segment {
        Segment::Literal(literal) => return Ok(Part::Text(encode(literal))),
        Segment::One(name) => (name, encode),
        Segment::Many(name) => (name, encode_segments),
    };
    let matcher = rule
        .params
        .iter()
        .find_map(|(param, matcher)| (param == name).then_some(matcher));
    // The loader refuses a placeholder without a matcher.
    let matcher = matcher.expect("every placeholder has a matcher");
    let parameter = Parameter::Path(name.clone());
    let part = value_part(matcher, &parameter, value, encoded)?;
    // A document can write as an escape what a path segment cannot hold, such as `/`; its serialisation holds the
    // character itself.
    if let (Matcher::Document(_), Part::Text(text)) = (matcher, &part)
        && RequestPath::parse(&format!("/{text}")).is_err()
    {
        let miss = ValueMiss::DocumentNotAPath;
        return Err(Miss::Value { parameter, miss });
    }
    Ok(part)
}

/// Encodes each segment of a `{name...}` value.
fn encode_segments(value: &str) -> String {
    value.split('/').map(encode).collect::<Vec<_>>().join("/")
}

fn query_parts<'a>(rule: &'a Rule, query: &Query, parts: &mut Vec<Part<'a>>) -> Result<(), Miss> {
    let mut separator = '?';
    for param in &rule.query {
        let name = || param.name.clone();
        let mut values = query.pairs().iter().filter(|(name, _)| *name == param.name);
        let Some((_, value)) = values.next() else {
            if param.required {
                return Err(Miss::QueryRequired { name: name() });
            }
            continue;
        };
        if values.next().is_some() {
            return Err(Miss::QueryRepeated { name: name() });
        }
        parts.push(Part::Text(format!("{separator}{}=", encode(&param.name))));
        parts.push(value_part(&param.matcher, &Parameter::Query(name()), value, encode)?);
        separator = '&';
    }
    let listed = |name: &String| rule.query.iter().any(|param| param.name == *name);
    match query.pairs().iter().find(|(name, _)| !listed(name)) {
        Some((name, _)) => Err(Miss::QueryUnlisted { name: name.clone() }),
        None => Ok(()),
    }
}

fn value_part<'a>(
    matcher: &'a Matcher,
    parameter: &Parameter,
    value: &str,
    encoded: fn(&str) -> String,
) -> Result<Part<'a>, Miss> {
    let checked = match matcher {
        Matcher::Text(matcher) if matcher.matches(value) => Ok(Part::Text(encoded(value))),
        Matcher::Text(_) => Err(ValueMiss::Text {
            value: value.to_owned(),
        }),
        Matcher::Document(schema) => document(schema, value).map(|document| Part::Text(encoded(&document))),
        Matcher::Container(_) if ["", ".", ".."].contains(&value) || value.contains('/') => {
            Err(ValueMiss::NotAContainerName)
        }
        Matcher::Container(matcher) => Ok(Part::Container {
            matcher,
            parameter: parameter.clone(),
            name: value.to_owned(),
        }),
    };
    checked.map_err(|miss| Miss::Value {
        parameter: parameter.clone(),
        miss,
    })
}

/// The proxy's own serialisation of the document in `text`.
fn document(schema: &Schema, text: &str) -> Result<String, ValueMiss> {
    let document = parse_json(text.as_bytes()).map_err(ValueMiss::Json)?;
    schema.check(&document).map_err(ValueMiss::Document)?;
    Ok(document.to_string())
}

fn check_body(rule: Option<&BodyRule>, body: &Body) -> Result<(), Miss> {
    match (rule, body) {
        (None, Body::None) => Ok(()),
        (None, Body::Json(_) | Body::NotJson) => Err(Miss::BodyUnexpected),
        (Some(rule), Body::None) if rule.required => Err(Miss::BodyRequired),
        (Some(_), Body::None) => Ok(()),
        (Some(_), Body::NotJson) => Err(Miss::BodyNotJson),
        (Some(rule), Body::Json(document)) => rule.schema.check(document).map_err(Miss::BodyDocument),
    }
}
