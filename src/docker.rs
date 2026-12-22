//! The boundary to Docker: what the proxy sends it and what comes back.

use std::future::poll_fn;
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::client::conn::http1;
use hyper::header::{CONTENT_TYPE, HOST, HeaderValue};
use hyper::http::uri::InvalidUri;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;

use crate::sys;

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

/// Docker behind its unix socket. Each request has a connection of its own.
pub struct SocketDocker {
    socket: PathBuf,
}

impl SocketDocker {
    pub fn new(socket: impl Into<PathBuf>) -> SocketDocker {
        SocketDocker { socket: socket.into() }
    }
}

impl Docker for SocketDocker {
    async fn send(&self, request: DockerRequest) -> Result<Response<ReplyBody>, DockerError> {
        let request = http_request(request)?;
        let stream = sys::connect(&self.socket)
            .await
            .map_err(|source| DockerError::Connect {
                socket: self.socket.clone(),
                source,
            })?;
        let (mut sender, mut connection) = http1::handshake(TokioIo::new(stream)).await.map_err(broken)?;
        let mut reply = pin!(sender.send_request(request));
        let mut ended = false;
        let reply = poll_fn(|context| {
            // Its error goes to `reply`.
            ended = ended || Pin::new(&mut connection).poll(context).is_ready();
            reply.as_mut().poll(context)
        });
        let reply = reply.await.map_err(broken)?;
        let connection = (!ended).then_some(connection);
        Ok(reply.map(|body| BodyExt::boxed(ConnectionBody { body, connection })))
    }
}

fn http_request(request: DockerRequest) -> Result<Request<Full<Bytes>>, DockerError> {
    let has_body = request.body.is_some();
    let mut http = Request::new(Full::new(request.body.unwrap_or_default()));
    *http.method_mut() = request.method;
    *http.uri_mut() = request.target.parse().map_err(DockerError::Target)?;
    let headers = http.headers_mut();
    headers.insert(HOST, HeaderValue::from_static("docker"));
    if has_body {
        // hyper adds `Content-Length`.
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    Ok(http)
}

fn broken(error: hyper::Error) -> DockerError {
    DockerError::Unreadable(AnswerFault::Connection(error))
}

type DockerConnection = http1::Connection<TokioIo<sys::Stream>, Full<Bytes>>;

/// The body of a reply and the connection it arrives on. Reading the one drives the other, and both end together.
struct ConnectionBody {
    body: Incoming,
    /// `None` once it has ended.
    connection: Option<DockerConnection>,
}

impl Body for ConnectionBody {
    type Data = Bytes;
    type Error = DockerError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, DockerError>>> {
        // Its error goes to `body`.
        if let Some(connection) = &mut self.connection
            && Pin::new(connection).poll(context).is_ready()
        {
            self.connection = None;
        }
        Pin::new(&mut self.body)
            .poll_frame(context)
            .map(|frame| frame.map(|frame| frame.map_err(broken)))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// Why there is no answer from Docker that can be used.
#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    #[error("cannot connect to {}", socket.display())]
    Connect { socket: PathBuf, source: std::io::Error },
    /// It is longer than an HTTP request of the proxy can be.
    #[error("cannot write the target of the request")]
    Target(#[source] InvalidUri),
    #[error("no answer within {bound:?}")]
    NoAnswer { bound: Duration },
    #[error("unreadable answer")]
    Unreadable(#[source] AnswerFault),
}

/// What is wrong with an answer of Docker's.
#[derive(Debug, thiserror::Error)]
pub enum AnswerFault {
    /// It ended early, or what came is not HTTP.
    #[error("the connection failed")]
    Connection(#[source] hyper::Error),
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

#[cfg(test)]
#[path = "docker_tests.rs"]
mod docker_tests;
