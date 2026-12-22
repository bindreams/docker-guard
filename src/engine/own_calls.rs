//! What the proxy asks Docker for itself.

use std::collections::HashMap;
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::http::response::Parts;
use hyper::{Method, StatusCode};
use serde_json::{Map, Value};

use super::{OwnCall, OwnCallFailure, Reason};
use crate::docker::{AnswerFault, Docker, DockerError, DockerRequest};
use crate::request::{ApiVersion, encode};

/// The largest reply read whole.
const MAX_REPLY: usize = 4 * 1024 * 1024;

/// The proxy's own calls for one client request.
pub(super) struct OwnCalls<'a, D> {
    docker: &'a D,
    bound: Duration,
    /// By the name asked for: two rules can name one container.
    containers: HashMap<String, Lookup>,
}

pub(super) enum Lookup {
    Found {
        id: String,
        labels: HashMap<String, String>,
    },
    /// Docker answered 404, with this message.
    NotFound { message: String },
}

impl<'a, D: Docker> OwnCalls<'a, D> {
    pub(super) fn new(docker: &'a D, bound: Duration) -> OwnCalls<'a, D> {
        OwnCalls {
            docker,
            bound,
            containers: HashMap::new(),
        }
    }

    /// The daemon's current API version.
    pub(super) async fn api_version(&self) -> Result<ApiVersion, Reason> {
        let call = OwnCall::VersionPing;
        let (head, _) = self.ask(call, Method::HEAD, "/_ping".to_owned()).await?;
        if !head.status.is_success() {
            return Err(refused(call, head.status));
        }
        let version = head.headers.get("api-version").and_then(|value| value.to_str().ok());
        let version = version.and_then(|version| version.parse().ok());
        version.ok_or_else(|| unreadable(call, AnswerFault::ApiVersion))
    }

    /// The container `name` names: a name, an ID or a prefix of one, and not empty, `.` or `..`, nor with a `/`.
    pub(super) async fn container(&mut self, name: &str) -> Result<&Lookup, Reason> {
        if !self.containers.contains_key(name) {
            let lookup = self.look_up(name).await?;
            self.containers.insert(name.to_owned(), lookup);
        }
        Ok(&self.containers[name])
    }

    async fn look_up(&self, name: &str) -> Result<Lookup, Reason> {
        let call = OwnCall::ContainerLookup;
        let target = format!("/containers/{}/json", encode(name));
        let (head, body) = self.ask(call, Method::GET, target).await?;
        let read: fn(&_) -> _ = match head.status {
            StatusCode::NOT_FOUND => not_found,
            status if status.is_success() => found,
            status => return Err(refused(call, status)),
        };
        // Read as any value first: serde_json's error for a wrong type would quote the reply.
        // Not `parse_json`, whose rules are for a client's document: Docker's labels may differ only in case.
        serde_json::from_slice(&body)
            .map_err(AnswerFault::NotJson)
            .and_then(|document| read(&document))
            .map_err(|fault| unreadable(call, fault))
    }

    async fn ask(&self, call: OwnCall, method: Method, target: String) -> Result<(Parts, Vec<u8>), Reason> {
        let answer = own_call(self.docker, self.bound, method, target).await;
        answer.map_err(|error| failed(call, error))
    }
}

/// Sends a request of the proxy's own, without a body, and reads the reply whole. `bound` is for all of it.
pub(crate) async fn own_call<D: Docker>(
    docker: &D,
    bound: Duration,
    method: Method,
    target: String,
) -> Result<(Parts, Vec<u8>), DockerError> {
    let request = DockerRequest {
        method,
        target,
        body: None,
    };
    let exchange = async {
        let (head, mut body) = docker.send(request).await?.into_parts();
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            // Trailers are not read.
            let Ok(chunk) = frame?.into_data() else { continue };
            if bytes.len() + chunk.len() > MAX_REPLY {
                return Err(DockerError::Unreadable(AnswerFault::TooLarge { limit: MAX_REPLY }));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((head, bytes))
    };
    tokio::time::timeout(bound, exchange)
        .await
        .unwrap_or(Err(DockerError::NoAnswer { bound }))
}

/// Reads the reply to an inspect.
fn found(inspect: &Value) -> Result<Lookup, AnswerFault> {
    let mut labels = HashMap::new();
    let config = optional_object(inspect.get("Config"), "Config")?;
    let written = optional_object(config.and_then(|config| config.get("Labels")), "Config.Labels")?;
    for (key, value) in written.into_iter().flatten() {
        let value = value.as_str().ok_or(AnswerFault::Field {
            field: "Config.Labels",
            expected: "a map of strings",
        })?;
        labels.insert(key.clone(), value.to_owned());
    }
    Ok(Lookup::Found {
        id: string(inspect, "Id")?,
        labels,
    })
}

fn not_found(error: &Value) -> Result<Lookup, AnswerFault> {
    Ok(Lookup::NotFound {
        message: string(error, "message")?,
    })
}

fn string(document: &Value, field: &'static str) -> Result<String, AnswerFault> {
    let value = document.get(field).and_then(Value::as_str);
    value.map(str::to_owned).ok_or(AnswerFault::Field {
        field,
        expected: "a string",
    })
}

/// The object in a field that may be absent or `null`. `field` is its name in an error.
fn optional_object<'v>(
    value: Option<&'v Value>,
    field: &'static str,
) -> Result<Option<&'v Map<String, Value>>, AnswerFault> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(object)) => Ok(Some(object)),
        Some(_) => Err(AnswerFault::Field {
            field,
            expected: "an object",
        }),
    }
}

fn failed(call: OwnCall, error: DockerError) -> Reason {
    Reason::Docker {
        call,
        failure: OwnCallFailure::Docker(error),
    }
}

fn unreadable(call: OwnCall, fault: AnswerFault) -> Reason {
    failed(call, DockerError::Unreadable(fault))
}

/// Docker answered with a status the call has no use for.
fn refused(call: OwnCall, status: StatusCode) -> Reason {
    Reason::Docker {
        call,
        failure: OwnCallFailure::Status(status),
    }
}
