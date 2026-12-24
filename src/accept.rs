//! Accepting connections.

use std::io;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::sys;

/// Between two tries of `accept` while the reason against it is out of the proxy's hands. Nothing tells when that ends.
const MACHINE_PAUSE: Duration = Duration::from_secs(1);

/// Where connections come from.
pub trait Listener: Send + 'static {
    type Io: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    fn accept(&mut self) -> impl Future<Output = io::Result<Self::Io>> + Send;
}

impl Listener for TcpListener {
    type Io = TcpStream;

    async fn accept(&mut self) -> io::Result<TcpStream> {
        let (stream, _) = TcpListener::accept(self).await?;
        Ok(stream)
    }
}

/// What to do after an error of `accept`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceptOutcome {
    /// It concerns one connection: accept the next.
    Retry,
    /// The process has no file descriptor left: accept again when an open connection has ended.
    WaitForRoom,
    /// The reason is out of the proxy's hands, or unknown: accept again after a while.
    WaitForMachine,
    /// The listener is not one that can work.
    Fatal,
}

impl AcceptOutcome {
    /// For an error that means the same on every platform.
    pub(crate) fn of_kind(kind: io::ErrorKind) -> AcceptOutcome {
        match kind {
            io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset | io::ErrorKind::Interrupted => {
                AcceptOutcome::Retry
            }
            _ => AcceptOutcome::WaitForMachine,
        }
    }
}

/// What the accept loops tell of the errors they go on after.
#[derive(Debug)]
pub(crate) enum AcceptReport<'a> {
    /// An error of one connection.
    Failed(&'a io::Error),
    /// A loop has to wait before it can accept, and none did, or not for this error.
    Paused(&'a io::Error),
    /// No loop waits any more. Holds the error of the last [`AcceptReport::Paused`].
    Resumed(&'a io::Error),
}

/// What every accept loop of the process shares. A clone is the same one.
///
/// It counts the open connections: a loop without a connection of its own can then wait for another's to end. The
/// loops also report their errors through it.
#[derive(Clone, Default)]
pub struct Connections(Arc<Shared>);

/// Where the loops' reports go.
type Reader = dyn Fn(AcceptReport<'_>) + Send + Sync;

#[derive(Default)]
struct Shared {
    counts: watch::Sender<Counts>,
    report: OnceLock<Box<Reader>>,
    pause: Mutex<Option<Pause>>,
}

#[derive(Default)]
struct Counts {
    open: usize,
    /// How many have ended since the start.
    ended: u64,
}

/// While any loop waits before it can accept.
struct Pause {
    /// The one last told.
    error: io::Error,
    /// How many loops wait.
    loops: usize,
}

/// What tells one error of `accept` from another.
type ErrorId = (Option<i32>, io::ErrorKind);

fn id(error: &io::Error) -> ErrorId {
    (error.raw_os_error(), error.kind())
}

/// Counts a connection as open until dropped.
struct OpenConnection(Connections);

impl Connections {
    /// Hands what the loops report to `report`. Without this it is dropped. Called once, before the loops run.
    pub(crate) fn report_to(&self, report: impl Fn(AcceptReport<'_>) + Send + Sync + 'static) {
        let set = self.0.report.set(Box::new(report));
        debug_assert!(set.is_ok(), "the reports already have a reader");
    }

    fn report(&self, report: AcceptReport<'_>) {
        if let Some(reader) = self.0.report.get() {
            reader(report);
        }
    }

    /// A loop waits because of `error`. `waits_for` is that loop's own: the error it already waits for, if it does.
    fn pause(&self, error: io::Error, waits_for: &mut Option<ErrorId>) {
        let before = waits_for.replace(id(&error));
        // Compared with the loop's own error, so that two loops with different ones are not told in turn for ever.
        if before == *waits_for {
            return;
        }
        // The reports are made under the lock, so they come in the order of what they tell.
        let mut pause = self.0.pause.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *pause {
            Some(pause) => {
                pause.loops += usize::from(before.is_none());
                if id(&pause.error) != id(&error) {
                    self.report(AcceptReport::Paused(&error));
                    pause.error = error;
                }
            }
            None => {
                self.report(AcceptReport::Paused(&error));
                *pause = Some(Pause { error, loops: 1 });
            }
        }
    }

    /// A loop that had [`Connections::pause`]d has accepted.
    fn resume(&self) {
        let mut pause = self.0.pause.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(waiting) = &mut *pause else {
            debug_assert!(false, "no loop waits");
            return;
        };
        waiting.loops -= 1;
        if waiting.loops == 0 {
            self.report(AcceptReport::Resumed(&waiting.error));
            *pause = None;
        }
    }

    fn open(&self) -> OpenConnection {
        self.0.counts.send_modify(|counts| counts.open += 1);
        OpenConnection(self.clone())
    }

    fn ended(&self) -> u64 {
        self.0.counts.borrow().ended
    }

    /// Whether a connection has ended since [`Connections::ended`] was `before`, or one is open that can.
    fn can_end_since(&self, before: u64) -> bool {
        let counts = self.0.counts.borrow();
        counts.ended != before || counts.open > 0
    }

    /// Waits until a connection has ended since [`Connections::ended`] was `before`.
    async fn end_since(&self, before: u64) {
        let mut counts = self.0.counts.subscribe();
        // Fails only without a sender, and `self` holds it.
        let _ = counts.wait_for(|counts| counts.ended != before).await;
    }
}

impl Drop for OpenConnection {
    fn drop(&mut self) {
        self.0.0.counts.send_modify(|counts| {
            counts.open -= 1;
            counts.ended += 1;
        });
    }
}

/// Runs `serve_one` as a task for each connection. Returns the error after which `listener` cannot go on.
pub async fn accept_each<L, F, Fut>(mut listener: L, open: Connections, serve_one: F) -> io::Error
where
    L: Listener,
    F: Fn(L::Io) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut waits_for = None;
    loop {
        // Read before `accept`, so that a connection that ends between its error and the wait is not missed.
        let ended = open.ended();
        match listener.accept().await {
            Ok(io) => {
                if waits_for.take().is_some() {
                    open.resume();
                }
                let connection = open.open();
                let served = serve_one(io);
                tokio::spawn(async move {
                    // Dropped after `served`, and so after the connection is closed.
                    let _connection = connection;
                    served.await;
                });
            }
            Err(error) => match sys::accept_outcome(&error) {
                AcceptOutcome::Retry => open.report(AcceptReport::Failed(&error)),
                AcceptOutcome::WaitForRoom if open.can_end_since(ended) => {
                    open.pause(error, &mut waits_for);
                    open.end_since(ended).await;
                }
                // Without a connection whose end would make room, a raised limit may.
                AcceptOutcome::WaitForRoom | AcceptOutcome::WaitForMachine => {
                    open.pause(error, &mut waits_for);
                    tokio::time::sleep(MACHINE_PAUSE).await;
                }
                AcceptOutcome::Fatal => return error,
            },
        }
    }
}
