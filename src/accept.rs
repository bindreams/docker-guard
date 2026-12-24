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
    /// The machine is short of something that another process may hold, or a firewall or a security module says no:
    /// accept again after a while.
    WaitForMachine,
    /// The listener does not work.
    Fatal,
}

impl AcceptOutcome {
    /// For an error that means the same on every platform.
    pub(crate) fn of_kind(kind: io::ErrorKind) -> AcceptOutcome {
        match kind {
            io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset | io::ErrorKind::Interrupted => {
                AcceptOutcome::Retry
            }
            _ => AcceptOutcome::Fatal,
        }
    }
}

/// What the accept loops tell of the errors they go on after.
#[derive(Debug)]
pub(crate) enum AcceptReport<'a> {
    /// An error of one connection.
    Failed(&'a io::Error),
    /// A loop has to wait before it can accept, and none did.
    Paused(&'a io::Error),
    /// No loop waits any more. Holds the error that [`AcceptReport::Paused`] did.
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
    error: io::Error,
    /// How many loops wait.
    loops: usize,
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

    /// One more loop waits.
    fn pause(&self, error: io::Error) {
        // The reports are made under the lock, so they come in the order of what they tell.
        let mut pause = self.0.pause.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *pause {
            Some(pause) => pause.loops += 1,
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
    // Whether this loop is one of those that wait.
    let mut waits = false;
    loop {
        // Read before `accept`, so that a connection that ends between its error and the wait is not missed.
        let ended = open.ended();
        match listener.accept().await {
            Ok(io) => {
                if std::mem::take(&mut waits) {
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
                    if !std::mem::replace(&mut waits, true) {
                        open.pause(error);
                    }
                    open.end_since(ended).await;
                }
                AcceptOutcome::WaitForMachine => {
                    if !std::mem::replace(&mut waits, true) {
                        open.pause(error);
                    }
                    tokio::time::sleep(MACHINE_PAUSE).await;
                }
                AcceptOutcome::WaitForRoom | AcceptOutcome::Fatal => return error,
            },
        }
    }
}
