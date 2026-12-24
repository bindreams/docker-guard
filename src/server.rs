//! Serving clients over HTTP.

use std::error::Error as _;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::sync::mpsc;

use crate::accept::{AcceptReport, Connections, Listener, accept_each};
use crate::docker::{Docker, DockerRequest};
use crate::engine::{ClientRequest, Decision, Reason, decide};
use crate::log::{Event, Log, Verdict};
use crate::policy::{KeepTree, Policy};
use crate::reply::{self, ClientBody, ClientReply, CutReport, ReplyError};
use crate::request::Query;
use crate::with_causes;

mod last_flush;
mod read;

use last_flush::LastFlush;

/// How long the proxy waits for what it does not control.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// For a client to send its request head, from the accept.
    pub client_head: Duration,
    /// For a client to send its request body.
    pub client_body: Duration,
    /// For Docker to answer a request of the proxy's own, to the end of the reply.
    pub own_call: Duration,
    /// For the proxy to answer the `health` command.
    pub health_ask: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            client_head: Duration::from_secs(30),
            client_body: Duration::from_secs(30),
            own_call: Duration::from_secs(10),
            health_ask: Duration::from_secs(12),
        }
    }
}

/// Why the proxy stopped.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("cannot accept connections")]
    Accept(#[source] io::Error),
    #[error("cannot write the log")]
    Log(#[source] io::Error),
}

/// Serves the clients `listener` accepts, one request for each connection, until it cannot go on.
///
/// The accept errors of every loop that shares `open` go to `log`, from this call on.
pub fn serve<D: Docker, L: Listener>(
    listener: L,
    open: Connections,
    policy: Arc<Policy>,
    docker: Arc<D>,
    limits: Limits,
    log: Log,
) -> impl Future<Output = ServeError> + Send {
    let (failure, mut failures) = mpsc::channel(1);
    let journal = Arc::new(Journal { log, failure });
    // Not in the future: the other loops of `open` may run before it does.
    let accepts = Arc::clone(&journal);
    open.report_to(move |report| accepts.accept(report));
    let proxy = Arc::new(Proxy {
        policy,
        docker,
        limits,
        journal,
        requests: AtomicU64::new(0),
    });
    async move {
        let accepting = accept_each(listener, open, |io| {
            let proxy = Arc::clone(&proxy);
            async move { proxy.serve_connection(io).await }
        });
        tokio::select! {
            biased;
            Some(error) = failures.recv() => ServeError::Log(error),
            error = accepting => ServeError::Accept(error),
        }
    }
}

/// The log, and the way to end the proxy when it cannot be written.
struct Journal {
    log: Log,
    failure: mpsc::Sender<io::Error>,
}

/// The log could not be written, and the proxy is ending. The request at hand gets no reply.
#[derive(Debug, thiserror::Error)]
#[error("the log cannot be written")]
struct LogFailed;

impl Journal {
    fn write(&self, event: &Event) -> Result<(), LogFailed> {
        self.log.write(event).map_err(|error| {
            // If the channel is full, an earlier failure is ending the proxy already.
            let _ = self.failure.try_send(error);
            LogFailed
        })
    }

    fn accept(&self, report: AcceptReport<'_>) {
        let event = match report {
            AcceptReport::Failed(error) => Event::AcceptFailed {
                reason: error.to_string(),
            },
            AcceptReport::Paused(error) => Event::AcceptPaused {
                reason: error.to_string(),
            },
            AcceptReport::Resumed(error) => Event::AcceptResumed {
                reason: error.to_string(),
            },
        };
        // Nothing is left to stop here: a failure ends the proxy.
        let _ = self.write(&event);
    }
}

/// Whether an error of hyper's is one of the proxy's own, which the log has already, or cannot take.
fn reported(error: &hyper::Error) -> bool {
    error
        .source()
        .is_some_and(|source| source.is::<ReplyError>() || source.is::<LogFailed>())
}

struct Proxy<D> {
    policy: Arc<Policy>,
    docker: Arc<D>,
    limits: Limits,
    journal: Arc<Journal>,
    /// How many requests there were.
    requests: AtomicU64,
}

/// A request that is forwarded: a [`Decision::Forward`].
struct Forward {
    rule: usize,
    request: DockerRequest,
    keep: Option<Arc<KeepTree>>,
}

/// A request that is not forwarded.
struct Refused {
    verdict: Verdict,
    /// For the log.
    reason: String,
    response: Response<ClientBody>,
}

impl<D: Docker> Proxy<D> {
    async fn serve_connection<Io>(&self, io: Io)
    where
        Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        // The number of the connection's request, once it has one.
        let number = OnceLock::new();
        let last_flush = LastFlush::default();
        let service = service_fn(|request| async {
            // Not before this runs: hyper drops it unpolled if the client has left by then.
            let id = *number.get_or_init(|| self.requests.fetch_add(1, Ordering::Relaxed) + 1);
            let reply = self.reply(id, request).await;
            reply.map(|response| response.map(|body| last_flush.body(body)))
        });
        let mut connection = http1::Builder::new()
            .keep_alive(false)
            .timer(TokioTimer::new())
            .header_read_timeout(self.limits.client_head)
            .serve_connection(last_flush.io(TokioIo::new(io)), service);
        let Err(error) = (&mut connection).await else { return };
        let event = match number.get() {
            None => {
                let sent_nothing = error.is_timeout() && connection.into_parts().read_buf.is_empty();
                if sent_nothing {
                    return;
                }
                Event::Connection {
                    reason: with_causes(&error),
                }
            }
            // hyper refuses what the proxy gave it.
            Some(&id) if error.is_user() && !reported(&error) => Event::Cut {
                id,
                reason: with_causes(&error),
            },
            // The client has left, or what ended the reply is reported where it arose.
            Some(_) => return,
        };
        // Nothing is left to stop here: a failure ends the proxy.
        let _ = self.journal.write(&event);
    }

    async fn reply(&self, id: u64, request: Request<Incoming>) -> Result<Response<ClientBody>, LogFailed> {
        let (head, body) = request.into_parts();
        let query = Query::parse(head.uri.query());
        let query_keys = query.as_ref().ok().map(Query::pairs);
        let query_keys = query_keys.map(|pairs| pairs.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>());

        let decided = match read::client_request(&head, query, body, self.limits.client_body).await {
            Ok(request) => self.decide(&request).await,
            Err(error) => Err(Refused {
                verdict: Verdict::Deny,
                reason: error.for_log(),
                response: reply::error(error.status(), &with_causes(&error)),
            }),
        };

        let line = |rule, decision, status, reason| Event::Request {
            id,
            method: head.method.as_str(),
            path: head.uri.path(),
            query_keys: query_keys
                .as_ref()
                .map(|keys| keys.iter().map(String::as_str).collect()),
            rule,
            decision,
            status,
            reason,
        };
        match decided {
            Ok(forward) => {
                self.journal
                    .write(&line(Some(forward.rule), Verdict::Allow, None, None))?;
                self.forward(id, forward).await
            }
            Err(refused) => {
                let status = refused.response.status().as_u16();
                self.journal
                    .write(&line(None, refused.verdict, Some(status), Some(refused.reason)))?;
                Ok(refused.response)
            }
        }
    }

    async fn decide(&self, request: &ClientRequest) -> Result<Forward, Refused> {
        match decide(&self.policy, request, &*self.docker, self.limits.own_call).await {
            Decision::Forward { rule, request, keep } => Ok(Forward { rule, request, keep }),
            Decision::Refuse(refusal) => Err(Refused {
                verdict: match refusal.reason {
                    Reason::Docker { .. } => Verdict::Error,
                    Reason::NoRule(_) | Reason::NoSuchObject { .. } | Reason::Version { .. } => Verdict::Deny,
                },
                reason: refusal.reason.for_log(),
                response: reply::refusal(&refusal),
            }),
        }
    }

    /// Sends a request to Docker and makes the client's reply of the answer.
    async fn forward(&self, id: u64, forward: Forward) -> Result<Response<ClientBody>, LogFailed> {
        let (response, reason) = match self.docker.send(forward.request).await {
            Ok(answer) => {
                let journal = Arc::clone(&self.journal);
                let on_cut: CutReport = Box::new(move |failure| {
                    let reason = with_causes(&failure);
                    // The reply is ending already: a failure ends the proxy.
                    let _ = journal.write(&Event::Cut { id, reason });
                });
                let ClientReply { response, failure } = reply::pass(answer, forward.keep, on_cut).await;
                (response, failure.map(|failure| with_causes(&failure)))
            }
            Err(error) => {
                let reason = with_causes(&error);
                (reply::error(StatusCode::BAD_GATEWAY, &reason), Some(reason))
            }
        };
        self.journal.write(&Event::Reply {
            id,
            status: response.status().as_u16(),
            reason,
        })?;
        Ok(response)
    }
}
