//! From a client's request and a policy to a decision.

use std::sync::Arc;
use std::time::Duration;

use hyper::Method;
use serde_json::Value;

use crate::docker::{Docker, DockerRequest};
use crate::policy::{KeepTree, Policy, Segment};
use crate::request::{ApiVersion, Query, RequestPath};

mod draft;
mod own_calls;
mod reason;

use draft::{Draft, LookUpOutcome};
use own_calls::OwnCalls;

pub(crate) use own_calls::own_call;

pub use reason::{Miss, OwnCall, OwnCallFailure, Parameter, Reason, Refusal, RuleMiss, ValueMiss};

/// The body of a client's request.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// No body, or one of length zero.
    None,
    Json(Value),
    /// A body that is not declared to be JSON.
    NotJson,
}

/// What a client asked.
#[derive(Clone, Debug, PartialEq)]
pub struct ClientRequest {
    pub method: Method,
    pub path: RequestPath,
    pub query: Query,
    pub body: Body,
}

#[derive(Debug)]
pub enum Decision {
    /// Send `request` to Docker, and cut the reply to `keep` if there is one.
    Forward {
        /// The index of the rule that allows it.
        rule: usize,
        request: DockerRequest,
        keep: Option<Arc<KeepTree>>,
    },
    Refuse(Refusal),
}

/// Matches `request` against the rules of `policy`. `docker` gets the proxy's own calls only, each bounded by `own_call`
/// from sending it to the end of its reply.
pub async fn decide<D: Docker>(policy: &Policy, request: &ClientRequest, docker: &D, own_call: Duration) -> Decision {
    first_match(policy, request, OwnCalls::new(docker, own_call))
        .await
        .unwrap_or_else(|reason| Decision::Refuse(reason.into()))
}

async fn first_match<D: Docker>(
    policy: &Policy,
    request: &ClientRequest,
    mut calls: OwnCalls<'_, D>,
) -> Result<Decision, Reason> {
    let mut misses = Vec::new();
    let mut not_found = None;
    let mut version_checked = false;
    for (index, rule) in policy.rules.iter().enumerate() {
        if !rule.methods.contains(&request.method) {
            continue;
        }
        let Some(path) = align(rule.path.segments(), &request.path.segments) else {
            continue;
        };
        let draft = match Draft::new(rule, &path, request) {
            Ok(draft) => draft,
            Err(miss) => {
                misses.push(RuleMiss { rule: index, miss });
                continue;
            }
        };
        if let Some(version) = request.path.version
            && !version_checked
        {
            check_version(policy.min_api_version, version, &calls).await?;
            version_checked = true;
        }
        match draft.look_up(&mut calls).await? {
            LookUpOutcome::Match(target) => {
                let version = request.path.version.map(|version| format!("/v{version}"));
                return Ok(Decision::Forward {
                    rule: index,
                    request: DockerRequest {
                        method: request.method.clone(),
                        target: version.unwrap_or_default() + &target,
                        body: match &request.body {
                            Body::Json(document) => Some(document.to_string().into()),
                            Body::None | Body::NotJson => None,
                        },
                    },
                    keep: rule.keep.clone(),
                });
            }
            LookUpOutcome::Miss(miss) => misses.push(RuleMiss { rule: index, miss }),
            LookUpOutcome::NotFound { message } => {
                not_found.get_or_insert(message);
            }
        }
    }
    Err(match not_found {
        Some(message) => Reason::NoSuchObject { message },
        None => Reason::NoRule(misses),
    })
}

async fn check_version<D: Docker>(
    oldest: Option<ApiVersion>,
    requested: ApiVersion,
    calls: &OwnCalls<'_, D>,
) -> Result<(), Reason> {
    let newest = calls.api_version().await?;
    let oldest = oldest.unwrap_or(newest);
    if (oldest..=newest).contains(&requested) {
        return Ok(());
    }
    Err(Reason::Version {
        requested,
        oldest,
        newest,
    })
}

/// Pairs each segment of a rule's path with the request segments it stands for, or `None` if the request has another
/// path. Placeholders stand for any value here.
fn align<'a>(template: &'a [Segment], mut path: &'a [String]) -> Option<Vec<(&'a Segment, &'a [String])>> {
    // What a `{name...}` takes beyond its one segment.
    let extra = path.len().checked_sub(template.len())?;
    let mut pairs = Vec::with_capacity(template.len());
    for segment in template {
        let count = match segment {
            Segment::Many { .. } => 1 + extra,
            Segment::Literal(_) | Segment::One { .. } => 1,
        };
        let (taken, rest) = path.split_at(count);
        if let Segment::Literal(literal) = segment
            && *literal != taken[0]
        {
            return None;
        }
        pairs.push((segment, taken));
        path = rest;
    }
    path.is_empty().then_some(pairs)
}
