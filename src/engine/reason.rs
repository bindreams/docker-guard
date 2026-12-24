//! Why a request is refused, and how that reads.

use hyper::StatusCode;

use crate::docker::DockerError;
use crate::policy::DocumentMiss;
use crate::request::{ApiVersion, JsonError};
use crate::with_causes;

/// The reply to a request that is not forwarded.
#[derive(Debug)]
pub struct Refusal {
    pub status: StatusCode,
    pub reason: Reason,
}

impl From<Reason> for Refusal {
    fn from(reason: Reason) -> Refusal {
        let status = match &reason {
            Reason::NoRule(_) => StatusCode::FORBIDDEN,
            Reason::NoSuchObject { .. } => StatusCode::NOT_FOUND,
            Reason::Version { .. } => StatusCode::BAD_REQUEST,
            Reason::Docker { .. } => StatusCode::BAD_GATEWAY,
        };
        Refusal { status, reason }
    }
}

#[derive(Debug)]
pub enum Reason {
    /// No rule matched. Holds the rules whose method and path did.
    NoRule(Vec<RuleMiss>),
    /// No rule matched, and Docker does not know an object the request names. `message` is Docker's.
    NoSuchObject { message: String },
    /// The version prefix is outside the accepted range.
    Version {
        requested: ApiVersion,
        oldest: ApiVersion,
        newest: ApiVersion,
    },
    /// A request of the proxy's own failed.
    Docker { call: OwnCall, failure: OwnCallFailure },
}

/// A rule and the first of its checks that failed.
#[derive(Debug)]
pub struct RuleMiss {
    pub rule: usize,
    pub miss: Miss,
}

#[derive(Debug)]
pub enum Miss {
    Value { parameter: Parameter, miss: ValueMiss },
    QueryRequired { name: String },
    QueryRepeated { name: String },
    QueryUnlisted { name: String },
    BodyRequired,
    BodyUnexpected,
    BodyNotJson,
    BodyDocument(DocumentMiss),
}

/// The name of a parameter and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parameter {
    Path(String),
    Query(String),
}

/// Why a matcher refuses a value.
#[derive(Debug)]
pub enum ValueMiss {
    Text {
        value: String,
    },
    Json(JsonError),
    Document(DocumentMiss),
    /// The document, written as a path, would be other segments than those the rule names.
    DocumentNotAPath,
    /// Empty, `.` or `..`, or has a `/`: a lookup would ask Docker for another path.
    NotAContainerName,
    Label {
        key: String,
    },
}

/// A request the proxy makes for itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnCall {
    VersionPing,
    ContainerLookup,
}

#[derive(Debug)]
pub enum OwnCallFailure {
    Docker(DockerError),
    /// Docker answered with this.
    Status(StatusCode),
}

#[derive(Clone, Copy)]
enum Reader {
    Client,
    Log,
}

impl Reason {
    /// For the client that asked. May quote its request.
    pub fn for_client(&self) -> String {
        self.text(Reader::Client)
    }

    /// For the log. Holds no value of the query, and nothing from a body.
    pub fn for_log(&self) -> String {
        self.text(Reader::Log)
    }

    fn text(&self, reader: Reader) -> String {
        match self {
            Reason::NoRule(misses) if misses.is_empty() => "no rule has this method and path".to_owned(),
            Reason::NoRule(misses) => {
                let misses: Vec<_> = misses
                    .iter()
                    .map(|RuleMiss { rule, miss }| format!("rule {rule}: {}", miss.text(reader)))
                    .collect();
                format!("no rule allows this: {}", misses.join("; "))
            }
            Reason::NoSuchObject { message } => match reader {
                Reader::Client => message.clone(),
                Reader::Log => "Docker knows no container of the name asked for".to_owned(),
            },
            Reason::Version {
                requested,
                oldest,
                newest,
            } => format!("API version {requested} is outside the accepted range, {oldest} to {newest}"),
            Reason::Docker { call, failure } => {
                let call = match call {
                    OwnCall::VersionPing => "version ping",
                    OwnCall::ContainerLookup => "container lookup",
                };
                match failure {
                    OwnCallFailure::Docker(error) => format!("the {call} failed: {}", with_causes(error)),
                    OwnCallFailure::Status(status) => {
                        format!("the {call} failed: Docker answered {}", status.as_u16())
                    }
                }
            }
        }
    }
}

impl Miss {
    fn text(&self, reader: Reader) -> String {
        match self {
            Miss::Value { parameter, miss } => {
                let parameter = match parameter {
                    Parameter::Path(name) => format!("path parameter `{name}`"),
                    Parameter::Query(name) => format!("query parameter `{name}`"),
                };
                format!("{parameter} {}", miss.text(reader))
            }
            Miss::QueryRequired { name } => format!("query parameter `{name}` is required"),
            Miss::QueryRepeated { name } => format!("query parameter `{name}` is repeated"),
            Miss::QueryUnlisted { name } => format!("query parameter `{name}` is not listed"),
            Miss::BodyRequired => "a body is required".to_owned(),
            Miss::BodyUnexpected => "the request has a body".to_owned(),
            Miss::BodyNotJson => "the body is not `application/json`".to_owned(),
            Miss::BodyDocument(miss) => format!("the body is refused: {}", document_text(miss, reader)),
        }
    }
}

impl ValueMiss {
    fn text(&self, reader: Reader) -> String {
        match (self, reader) {
            (ValueMiss::Text { value }, Reader::Client) => format!("does not match: {value:?}"),
            (ValueMiss::Text { .. }, Reader::Log) => "does not match".to_owned(),
            (ValueMiss::Json(error), Reader::Client) => format!("cannot be read as JSON: {error}"),
            (ValueMiss::Json(error), Reader::Log) => format!("cannot be read as JSON: {}", error.for_log()),
            (ValueMiss::Document(miss), _) => format!("is refused: {}", document_text(miss, reader)),
            (ValueMiss::DocumentNotAPath, _) => "holds a document that changes the path".to_owned(),
            (ValueMiss::NotAContainerName, _) => "names no container".to_owned(),
            (ValueMiss::Label { key }, _) => format!("names a container whose label `{key}` does not match"),
        }
    }
}

fn document_text(miss: &DocumentMiss, reader: Reader) -> String {
    match (miss, reader) {
        // The key is the document's; the declared name is the policy's.
        (DocumentMiss::CaseVariant { declared, .. }, Reader::Log) => {
            format!("a key differs only in case from {declared:?}")
        }
        (DocumentMiss::CaseVariant { .. }, Reader::Client) | (DocumentMiss::Schema { .. }, _) => miss.to_string(),
    }
}
