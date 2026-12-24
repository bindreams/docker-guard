//! The `health` command's question to the running proxy, and the proxy's answer.

use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use hyper::Method;
use tokio::io::AsyncWriteExt;

use crate::accept::{Connections, Listener, accept_each};
use crate::docker::Docker;
use crate::{engine, sys, with_causes};

pub use crate::sys::{HealthListener, health_listen};

/// The longest name Linux allows an abstract socket.
const MAX_NAME: usize = 107;

/// Why a policy file's path gives no name for a health socket.
#[derive(Debug, thiserror::Error)]
pub enum HealthNameError {
    #[error("cannot make the path of the policy file absolute")]
    Path(#[source] io::Error),
    /// A name made from what can be read of it could be another file's.
    #[error("the path of the policy file is not UTF-8")]
    NotUtf8,
    #[error("the health socket's name, made from the policy file's path, has {length} bytes; the limit is {MAX_NAME}")]
    TooLong { length: usize },
}

/// Why the running proxy gave no answer.
#[derive(Debug, thiserror::Error)]
pub enum HealthAskError {
    #[error("nothing listens on the health socket")]
    NotRunning,
    #[error("no answer in time")]
    NoAnswer,
    #[error("the proxy closed the connection without an answer")]
    Closed,
    #[error("the proxy's answer is neither `ok` nor an error: {line:?}")]
    Unreadable { line: String },
    #[error("cannot ask the proxy")]
    Io(#[from] io::Error),
}

/// What the running proxy answers: one line, written and read here.
#[derive(Debug, PartialEq, Eq)]
pub enum HealthReport {
    /// Docker answers.
    Ok,
    /// Docker does not answer as it should. Holds why.
    Failed(String),
}

/// Before the cause on the line of a [`HealthReport::Failed`].
const FAILED: &str = "error: ";

/// The line, without its end.
impl fmt::Display for HealthReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HealthReport::Ok => f.write_str("ok"),
            HealthReport::Failed(cause) => write!(f, "{FAILED}{cause}"),
        }
    }
}

impl FromStr for HealthReport {
    type Err = HealthAskError;

    /// The only error is [`HealthAskError::Unreadable`].
    fn from_str(line: &str) -> Result<HealthReport, HealthAskError> {
        if line == "ok" {
            return Ok(HealthReport::Ok);
        }
        let cause = line.strip_prefix(FAILED);
        let cause = cause.ok_or_else(|| HealthAskError::Unreadable { line: line.to_owned() })?;
        Ok(HealthReport::Failed(cause.to_owned()))
    }
}

/// What the proxy listening on the health socket `name` answers. `bound` is for the whole exchange, the connect
/// included.
pub fn health_ask(name: &str, bound: Duration) -> Result<HealthReport, HealthAskError> {
    sys::health_line(name, bound)?.parse()
}

/// The name of the health socket of the proxy for `policy_file`. It is made from the path alone: a symbolic link is not
/// followed, so `serve` and `health` need the same path.
pub fn socket_name(policy_file: &Path) -> Result<String, HealthNameError> {
    let path = std::path::absolute(policy_file).map_err(HealthNameError::Path)?;
    let name = format!("docker-guard/health/{}", path.to_str().ok_or(HealthNameError::NotUtf8)?);
    match name.len() {
        ..=MAX_NAME => Ok(name),
        length => Err(HealthNameError::TooLong { length }),
    }
}

/// Answers each asker with a [`HealthReport`]: whether Docker answers a ping within `own_call`. Returns the error after which
/// `listener` cannot go on.
pub async fn answer<D: Docker, L: Listener>(
    listener: L,
    open: Connections,
    docker: Arc<D>,
    own_call: Duration,
) -> io::Error {
    accept_each(listener, open, |mut asker| {
        let docker = Arc::clone(&docker);
        async move {
            let report = match engine::own_call(&*docker, own_call, Method::HEAD, "/_ping".to_owned()).await {
                Ok((head, _)) if head.status.is_success() => HealthReport::Ok,
                Ok((head, _)) => HealthReport::Failed(format!("Docker answered {}", head.status.as_u16())),
                Err(error) => HealthReport::Failed(with_causes(&error)),
            };
            // Fails when the asker has gone.
            let _ = asker.write_all(format!("{report}\n").as_bytes()).await;
        }
    })
    .await
}

#[cfg(test)]
#[path = "health_tests.rs"]
mod health_tests;
