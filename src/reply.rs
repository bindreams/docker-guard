//! What the client gets back.

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Body, Bytes, Frame};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderValue};
use hyper::http::response::Parts;
use hyper::{Response, StatusCode};
use serde::de::IgnoredAny;
use serde_json::{Value, json};

use crate::docker::{AnswerFault, DockerError, ReplyBody};
use crate::engine::{Reason, Refusal};
use crate::policy::KeepTree;
use crate::with_causes;

/// The largest document read under a `keep`.
const MAX_DOCUMENT: usize = 4 * 1024 * 1024;

const JSON: HeaderValue = HeaderValue::from_static("application/json");

/// The headers that describe a connection. The client's is not Docker's.
const CONNECTION_HEADERS: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The body of a reply to a client.
pub type ClientBody = BoxBody<Bytes, ReplyError>;

/// Called at most once, when a reply ends early after its head. A client that goes away is not that.
pub type CutReport = Box<dyn FnOnce(ReplyFailure) + Send + Sync>;

/// A reply to a client.
pub struct ClientReply {
    pub response: Response<ClientBody>,
    /// What is wrong with Docker's reply, if that is known before the head is sent.
    pub failure: Option<ReplyFailure>,
}

/// What can go wrong with a reply of Docker's. Quotes nothing from its body.
// The causes are shared because a cut reply has its failure twice: in the report and in the body's error.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ReplyFailure {
    #[error("Docker's reply broke off")]
    Body(#[source] Arc<DockerError>),
    /// A document that is not JSON or is too large.
    #[error("Docker's reply cannot be read")]
    Document(#[source] Arc<AnswerFault>),
    #[error("Docker's reply has a document that is neither an object nor an array")]
    NothingKept,
    /// An error of Docker's own, without a message to pass on.
    #[error("Docker answered {} and gave no message", status.as_u16())]
    ErrorReply {
        status: StatusCode,
        #[source]
        fault: Arc<AnswerFault>,
    },
}

/// Ends the body of a reply that is cut.
#[derive(Clone, Debug, thiserror::Error)]
#[error("the reply was cut")]
pub struct ReplyError(#[source] pub ReplyFailure);

/// The reply to a request that is not forwarded.
pub fn refusal(refusal: &Refusal) -> Response<ClientBody> {
    match &refusal.reason {
        Reason::NoSuchObject { message } => message_reply(refusal.status, message),
        reason => error(refusal.status, &reason.for_client()),
    }
}

/// A reply the proxy writes itself, in the shape of Docker's errors.
pub fn error(status: StatusCode, reason: &str) -> Response<ClientBody> {
    message_reply(status, &format!("docker proxy: {reason}"))
}

/// Turns Docker's reply into the client's, cut to `keep` if there is one.
///
/// With a `keep`, completes when the first document is there, or the end of a body without one: a reply that is bad
/// from its start becomes a 502. A failure after that ends the body with an error and goes to `on_cut`.
pub async fn pass(reply: Response<ReplyBody>, keep: Option<Arc<KeepTree>>, on_cut: CutReport) -> ClientReply {
    let (mut head, body) = reply.into_parts();
    for name in CONNECTION_HEADERS {
        head.headers.remove(name);
    }
    let Some(keep) = keep else {
        let mut on_cut = Some(on_cut);
        let body = body.map_err(move |error| cut(&mut on_cut, ReplyFailure::Body(Arc::new(error))));
        return ClientReply {
            response: respond(head, body.boxed()),
            failure: None,
        };
    };

    head.headers.remove(CONTENT_LENGTH);
    let mut documents = Documents::new(body);
    let first = poll_fn(|context| documents.poll_next(context)).await;
    let reduced = if head.status.is_success() || head.status == StatusCode::NOT_MODIFIED {
        reduce_success(first, documents, keep, on_cut)
    } else {
        head.headers.insert(CONTENT_TYPE, JSON);
        reduce_error(head.status, first)
    };
    match reduced {
        Ok(body) => ClientReply {
            response: respond(head, body),
            failure: None,
        },
        Err(failure) => {
            let status = match failure {
                ReplyFailure::ErrorReply { status, .. } => status,
                _ => StatusCode::BAD_GATEWAY,
            };
            ClientReply {
                response: error(status, &with_causes(&failure)),
                failure: Some(failure),
            }
        }
    }
}

/// `first` is what `documents` gave first.
fn reduce_success(
    first: Option<Result<Value, ReplyFailure>>,
    documents: Documents,
    keep: Arc<KeepTree>,
    on_cut: CutReport,
) -> Result<ClientBody, ReplyFailure> {
    let Some(first) = first else {
        return Ok(Empty::new().map_err(|never| match never {}).boxed());
    };
    let body = Reduced {
        first: Some(reduce(&keep, first?)?),
        documents,
        keep,
        on_cut: Some(on_cut),
    };
    Ok(body.boxed())
}

/// The body of an error reply cut to its message.
fn reduce_error(status: StatusCode, first: Option<Result<Value, ReplyFailure>>) -> Result<ClientBody, ReplyFailure> {
    let document = first.transpose().map_err(|failure| match failure {
        ReplyFailure::Document(fault) => ReplyFailure::ErrorReply { status, fault },
        failure => failure,
    })?;
    let message = document.as_ref().and_then(|document| document.get("message"));
    match message.and_then(Value::as_str) {
        Some(message) => Ok(message_body(message)),
        None => Err(ReplyFailure::ErrorReply {
            status,
            fault: Arc::new(AnswerFault::Field {
                field: "message",
                expected: "a string",
            }),
        }),
    }
}

/// A line with what `keep` leaves of a document.
fn reduce(keep: &KeepTree, document: Value) -> Result<Bytes, ReplyFailure> {
    let kept = keep.filter(document).ok_or(ReplyFailure::NothingKept)?;
    Ok(format!("{kept}\n").into())
}

/// Only the status and the headers of Docker's head go to the client.
fn respond(head: Parts, body: ClientBody) -> Response<ClientBody> {
    let mut response = Response::new(body);
    *response.status_mut() = head.status;
    *response.headers_mut() = head.headers;
    response
}

fn message_reply(status: StatusCode, message: &str) -> Response<ClientBody> {
    let mut response = Response::new(message_body(message));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, JSON);
    response
}

fn message_body(message: &str) -> ClientBody {
    let document = json!({ "message": message }).to_string();
    Full::from(document).map_err(|never| match never {}).boxed()
}

/// Reports `failure`, unless one was before, and makes the error that ends the body.
fn cut(on_cut: &mut Option<CutReport>, failure: ReplyFailure) -> ReplyError {
    if let Some(on_cut) = on_cut.take() {
        on_cut(failure.clone());
    }
    ReplyError(failure)
}

/// The JSON documents of a body, each as soon as its last byte is there.
struct Documents {
    body: ReplyBody,
    ended: bool,
    buffer: Vec<u8>,
    /// Where in `buffer` the next document starts, or the whitespace before it.
    start: usize,
    /// Whether `buffer` has to be looked at again: something changed since it held no whole document.
    unread: bool,
}

impl Documents {
    fn new(body: ReplyBody) -> Documents {
        Documents {
            body,
            ended: false,
            buffer: Vec::new(),
            start: 0,
            unread: false,
        }
    }

    /// `None` is the regular end of the body.
    fn poll_next(&mut self, context: &mut Context<'_>) -> Poll<Option<Result<Value, ReplyFailure>>> {
        loop {
            if self.unread {
                if let Some(document) = self.take_document().transpose() {
                    let failed = |fault| ReplyFailure::Document(Arc::new(fault));
                    return Poll::Ready(Some(document.map_err(failed)));
                }
                self.unread = false;
            }
            if self.ended {
                return Poll::Ready(None);
            }
            match ready!(Pin::new(&mut self.body).poll_frame(context)) {
                Some(Ok(frame)) => {
                    // Trailers are not read.
                    let Ok(chunk) = frame.into_data() else { continue };
                    self.buffer.drain(..self.start);
                    self.start = 0;
                    self.buffer.extend_from_slice(&chunk);
                }
                Some(Err(error)) => return Poll::Ready(Some(Err(ReplyFailure::Body(Arc::new(error))))),
                None => self.ended = true,
            }
            self.unread = true;
        }
    }

    /// The next document, or `None` if the buffer holds only a part of one that may still arrive.
    fn take_document(&mut self) -> Result<Option<Value>, AnswerFault> {
        let is_space = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
        self.start += self.buffer[self.start..]
            .iter()
            .take_while(|byte| is_space(byte))
            .count();
        let rest = &self.buffer[self.start..];
        // This runs again for each chunk of a document, so it builds no value until the document is whole.
        let mut stream = serde_json::Deserializer::from_slice(rest).into_iter::<IgnoredAny>();
        let (whole, length) = match stream.next() {
            None => return Ok(None),
            Some(Ok(IgnoredAny)) => (true, stream.byte_offset()),
            Some(Err(error)) if error.is_eof() && !self.ended => (false, rest.len()),
            Some(Err(error)) => return Err(AnswerFault::NotJson(error)),
        };
        if length > MAX_DOCUMENT {
            return Err(AnswerFault::TooLarge { limit: MAX_DOCUMENT });
        }
        if !whole {
            return Ok(None);
        }
        let document = serde_json::from_slice(&rest[..length]).map_err(AnswerFault::NotJson)?;
        self.start += length;
        Ok(Some(document))
    }
}

/// The body of a reply under a `keep`.
struct Reduced {
    first: Option<Bytes>,
    documents: Documents,
    keep: Arc<KeepTree>,
    on_cut: Option<CutReport>,
}

impl Body for Reduced {
    type Data = Bytes;
    type Error = ReplyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, ReplyError>>> {
        if let Some(first) = self.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(first))));
        }
        let Some(document) = ready!(self.documents.poll_next(context)) else {
            return Poll::Ready(None);
        };
        let line = document.and_then(|document| reduce(&self.keep, document));
        Poll::Ready(Some(
            line.map(Frame::data).map_err(|failure| cut(&mut self.on_cut, failure)),
        ))
    }
}

#[cfg(test)]
#[path = "reply_tests.rs"]
mod reply_tests;
