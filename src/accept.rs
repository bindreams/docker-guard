//! Accepting connections.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::sys;

/// Between two tries of `accept` while the machine is short of something. Nothing tells when that ends.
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
    /// The machine is short of something. An open connection may hold it, and so may another process: accept again when
    /// one has ended, and also after a while.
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

/// The connections the process has open. A clone counts the same ones, and every accept loop of the process has one:
/// a loop without a connection of its own can then wait for another's to end.
#[derive(Clone, Default)]
pub struct Connections(Arc<watch::Sender<Counts>>);

#[derive(Default)]
struct Counts {
    open: usize,
    /// How many have ended since the start.
    ended: u64,
}

/// Counts a connection as open until dropped.
struct OpenConnection(Connections);

impl Connections {
    fn open(&self) -> OpenConnection {
        self.0.send_modify(|counts| counts.open += 1);
        OpenConnection(self.clone())
    }

    fn ended(&self) -> u64 {
        self.0.borrow().ended
    }

    /// Waits until a connection has ended since [`Connections::ended`] was `before`. `false` if none is left that could.
    async fn end_since(&self, before: u64) -> bool {
        let mut counts = self.0.subscribe();
        let reached = counts.wait_for(|counts| counts.ended != before || counts.open == 0);
        reached.await.is_ok_and(|counts| counts.ended != before)
    }

    /// Like [`Connections::end_since`], but waits [`MACHINE_PAUSE`] at most, and that long is `true` too.
    async fn end_since_or_pause(&self, before: u64) -> bool {
        tokio::time::timeout(MACHINE_PAUSE, self.end_since(before))
            .await
            .unwrap_or(true)
    }
}

impl Drop for OpenConnection {
    fn drop(&mut self) {
        self.0.0.send_modify(|counts| {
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
    loop {
        // Read before `accept`, so that a connection that ends between its error and the wait is not missed.
        let ended = open.ended();
        match listener.accept().await {
            Ok(io) => {
                let connection = open.open();
                let served = serve_one(io);
                tokio::spawn(async move {
                    // Dropped after `served`, and so after the connection is closed.
                    let _connection = connection;
                    served.await;
                });
            }
            Err(error) => match sys::accept_outcome(&error) {
                AcceptOutcome::Retry => {}
                AcceptOutcome::WaitForRoom if open.end_since(ended).await => {}
                AcceptOutcome::WaitForMachine if open.end_since_or_pause(ended).await => {}
                AcceptOutcome::WaitForRoom | AcceptOutcome::WaitForMachine | AcceptOutcome::Fatal => return error,
            },
        }
    }
}
