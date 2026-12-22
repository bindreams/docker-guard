//! The `health` command's question to the running proxy, and the proxy's answer.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hyper::Method;
use tokio::io::AsyncWriteExt;

use crate::accept::{Connections, Listener, accept_each};
use crate::docker::Docker;
use crate::{engine, with_causes};

pub use crate::sys::{HealthListener, health_ask, health_listen};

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
    #[error("cannot ask the proxy")]
    Io(#[from] io::Error),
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

/// Answers each asker with a line: whether Docker answers a ping within `own_call`. Returns the error after which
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
            let line = match engine::own_call(&*docker, own_call, Method::HEAD, "/_ping".to_owned()).await {
                Ok((head, _)) if head.status.is_success() => "ok\n".to_owned(),
                Ok((head, _)) => format!("error: Docker answered {}\n", head.status.as_u16()),
                Err(error) => format!("error: {}\n", with_causes(&error)),
            };
            // Fails when the asker has gone.
            let _ = asker.write_all(line.as_bytes()).await;
        }
    })
    .await
}

#[cfg(test)]
#[path = "health_tests.rs"]
mod health_tests;
