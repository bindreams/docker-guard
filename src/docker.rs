//! The boundary to Docker: what the proxy sends it and what comes back.

use std::path::PathBuf;
use std::time::Duration;

use http_body_util::combinators::BoxBody;
use hyper::body::Bytes;
use hyper::{Method, Response};

/// A request the proxy built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockerRequest {
    pub method: Method,
    /// The path and the query as they go on the wire, encoded.
    pub target: String,
    /// A JSON document.
    pub body: Option<Bytes>,
}

/// The body of Docker's reply, read as it arrives. Dropping it abandons the request.
pub type ReplyBody = BoxBody<Bytes, DockerError>;

/// Docker's API.
pub trait Docker: Send + Sync + 'static {
    /// Sends one request. Completes with the head of the reply; dropping the future abandons the request.
    fn send(&self, request: DockerRequest) -> impl Future<Output = Result<Response<ReplyBody>, DockerError>> + Send;
}

/// Why there is no answer from Docker that can be used.
#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    #[error("cannot connect to {}", socket.display())]
    Connect { socket: PathBuf, source: std::io::Error },
    #[error("no answer within {bound:?}")]
    NoAnswer { bound: Duration },
    #[error("unreadable answer")]
    Unreadable(#[source] AnswerFault),
}

/// What is wrong with an answer of Docker's.
#[derive(Debug, thiserror::Error)]
pub enum AnswerFault {
    #[error("larger than {limit} bytes")]
    TooLarge { limit: usize },
    #[error("not JSON")]
    NotJson(#[source] serde_json::Error),
    /// The place and what belongs there.
    #[error("`{field}` is not {expected}")]
    Field {
        field: &'static str,
        expected: &'static str,
    },
    #[error("no `Api-Version` header that names a version")]
    ApiVersion,
}
