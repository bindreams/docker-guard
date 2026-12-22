//! From what hyper read of a request to a [`ClientRequest`].

use std::time::Duration;

use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::header::{CONNECTION, CONTENT_TYPE, EXPECT, HeaderValue, UPGRADE};
use hyper::http::request::Parts;
use hyper::{HeaderMap, StatusCode, Version};

use crate::engine::{Body, ClientRequest};
use crate::request::{JsonError, PathError, Query, QueryError, RequestPath, parse_json};
use crate::with_causes;

/// The largest body of a request.
const MAX_BODY: usize = 1024 * 1024;

/// Why a request is refused before a rule is tried. The message, with its causes, is for the client.
#[derive(Debug, thiserror::Error)]
pub(super) enum BadRequest {
    #[error("the request is not HTTP/1.1")]
    Version,
    #[error("the request target is not a path")]
    Target,
    #[error("the request asks for an upgrade")]
    Upgrade,
    #[error("the request has an `Expect` header")]
    Expect,
    #[error("cannot read the path")]
    Path(#[source] PathError),
    #[error("cannot read the query")]
    Query(#[source] QueryError),
    #[error("the body is larger than {MAX_BODY} bytes")]
    BodyTooLarge,
    #[error("the body did not arrive within {bound:?}")]
    BodyTooSlow { bound: Duration },
    #[error("the body cannot be read to its end")]
    BodyBroken(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the body cannot be read as JSON")]
    Json(#[source] JsonError),
}

impl BadRequest {
    pub(super) fn status(&self) -> StatusCode {
        match self {
            BadRequest::BodyTooSlow { .. } => StatusCode::REQUEST_TIMEOUT,
            _ => StatusCode::BAD_REQUEST,
        }
    }

    /// Holds nothing from the query or the body.
    pub(super) fn for_log(&self) -> String {
        match self {
            // The cause can quote the document's keys.
            BadRequest::Json(_) => self.to_string(),
            _ => with_causes(self),
        }
    }
}

/// `query` is that of `head`, read. The body has to arrive within `body_bound`.
pub(super) async fn client_request(
    head: &Parts,
    query: Result<Query, QueryError>,
    body: Incoming,
    body_bound: Duration,
) -> Result<ClientRequest, BadRequest> {
    if head.version != Version::HTTP_11 {
        return Err(BadRequest::Version);
    }
    if head.uri.authority().is_some() || !head.uri.path().starts_with('/') {
        return Err(BadRequest::Target);
    }
    if head.headers.contains_key(UPGRADE) || lists_upgrade(&head.headers) {
        return Err(BadRequest::Upgrade);
    }
    if head.headers.contains_key(EXPECT) {
        return Err(BadRequest::Expect);
    }
    let path = RequestPath::parse(head.uri.path()).map_err(BadRequest::Path)?;
    let query = query.map_err(BadRequest::Query)?;
    let bytes = tokio::time::timeout(body_bound, Limited::new(body, MAX_BODY).collect())
        .await
        .map_err(|_| BadRequest::BodyTooSlow { bound: body_bound })?
        .map_err(|error| match error.downcast::<LengthLimitError>() {
            Ok(_) => BadRequest::BodyTooLarge,
            Err(error) => BadRequest::BodyBroken(error),
        })?
        .to_bytes();
    let body = if bytes.is_empty() {
        Body::None
    } else if head.headers.get(CONTENT_TYPE).is_some_and(is_json) {
        Body::Json(parse_json(&bytes).map_err(BadRequest::Json)?)
    } else {
        Body::NotJson
    };
    Ok(ClientRequest {
        method: head.method.clone(),
        path,
        query,
        body,
    })
}

/// Whether a `Connection` header has the token `upgrade`.
fn lists_upgrade(headers: &HeaderMap) -> bool {
    let mut tokens = headers
        .get_all(CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|byte| *byte == b','));
    tokens.any(|token| token.trim_ascii().eq_ignore_ascii_case(b"upgrade"))
}

fn is_json(content_type: &HeaderValue) -> bool {
    let mut parts = content_type.as_bytes().split(|byte| *byte == b';');
    parts
        .next()
        .is_some_and(|essence| essence.trim_ascii().eq_ignore_ascii_case(b"application/json"))
}
