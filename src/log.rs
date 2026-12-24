//! The log: one JSON object a line.

use std::io::{self, Write};
use std::net::SocketAddr;
use std::sync::Mutex;

use jiff::Timestamp;
use serde::Serialize;

/// Writes each line whole, and flushes it, before the code that logs goes on.
pub struct Log(Mutex<Option<Box<dyn Write + Send>>>);

#[derive(Serialize)]
struct Line<'a> {
    time: String,
    #[serde(flatten)]
    event: &'a Event<'a>,
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub(crate) enum Event<'a> {
    /// The proxy is about to serve.
    Listening { address: SocketAddr },
    /// `accept` failed for one connection.
    AcceptFailed { reason: String },
    /// A listener has to wait before it can accept, and none did.
    AcceptPaused { reason: String },
    /// No listener waits any more. The reason is that of the `accept-paused` line.
    AcceptResumed { reason: String },
    /// A request was decided.
    Request {
        /// Counts requests from 1.
        id: u64,
        method: &'a str,
        /// As received, up to a `#`, where the `http` crate cuts a target.
        path: &'a str,
        /// `None` when the query cannot be read.
        query_keys: Option<Vec<&'a str>>,
        rule: Option<usize>,
        decision: Verdict,
        /// `None` for a forwarded request.
        status: Option<u16>,
        reason: Option<String>,
    },
    /// The head of the reply to a forwarded request was decided.
    Reply {
        id: u64,
        status: u16,
        reason: Option<String>,
    },
    /// A reply ended early, after its head, or hyper refused to write it.
    Cut { id: u64, reason: String },
    /// A connection failed before it had a request.
    Connection { reason: String },
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Verdict {
    Allow,
    Deny,
    /// The proxy could not decide: a request of its own to Docker failed.
    Error,
}

impl Log {
    pub fn new(sink: impl Write + Send + 'static) -> Log {
        Log(Mutex::new(Some(Box::new(sink))))
    }

    /// Writes that the proxy listens on `address`.
    pub fn listening(&self, address: SocketAddr) -> io::Result<()> {
        self.write(&Event::Listening { address })
    }

    /// After a write has failed, every later one fails too: the sink may hold a part of a line.
    pub(crate) fn write(&self, event: &Event) -> io::Result<()> {
        let time = Timestamp::now().to_string();
        let mut line = serde_json::to_vec(&Line { time, event })?;
        line.push(b'\n');
        let mut sink = self
            .0
            .lock()
            .map_err(|_| io::Error::other("an earlier write of the log panicked"))?;
        let open = sink
            .as_mut()
            .ok_or_else(|| io::Error::other("an earlier write of the log failed"))?;
        let written = open.write_all(&line).and_then(|()| open.flush());
        if written.is_err() {
            *sink = None;
        }
        written
    }
}
