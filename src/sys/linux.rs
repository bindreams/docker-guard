use std::io::{self, BufRead, BufReader};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{self, SocketAddr};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};

use crate::accept::{AcceptOutcome, Listener};
use crate::health::HealthAskError;

const ENOMEM: i32 = 12;
const ENFILE: i32 = 23;
const EMFILE: i32 = 24;
const ENOBUFS: i32 = 105;

// Errors of the network on the new connection, which accept(2) says to retry after.
const ENONET: i32 = 64;
const EPROTO: i32 = 71;
const ENOPROTOOPT: i32 = 92;
const EOPNOTSUPP: i32 = 95;
const ENETDOWN: i32 = 100;
const ENETUNREACH: i32 = 101;
const EHOSTDOWN: i32 = 112;
const EHOSTUNREACH: i32 = 113;

pub fn accept_outcome(error: &io::Error) -> AcceptOutcome {
    match error.raw_os_error() {
        Some(EMFILE) => AcceptOutcome::WaitForRoom,
        Some(ENOMEM | ENFILE | ENOBUFS) => AcceptOutcome::WaitForMachine,
        Some(ENONET | EPROTO | ENOPROTOOPT | EOPNOTSUPP | ENETDOWN | ENETUNREACH | EHOSTDOWN | EHOSTUNREACH) => {
            AcceptOutcome::Retry
        }
        _ => AcceptOutcome::of_kind(error.kind()),
    }
}

pub type Stream = UnixStream;
pub type HealthListener = UnixListener;

/// Connects to Docker's socket.
pub async fn connect(socket: &Path) -> io::Result<Stream> {
    UnixStream::connect(socket).await
}

/// Listens on the abstract socket `name`. The error is `AddrInUse` if another process does.
pub fn health_listen(name: &str) -> io::Result<HealthListener> {
    let listener = net::UnixListener::bind_addr(&SocketAddr::from_abstract_name(name)?)?;
    listener.set_nonblocking(true)?;
    UnixListener::from_std(listener)
}

/// The line that the process listening on the abstract socket `name` writes, without its end. `bound` is for the whole
/// exchange, the connect included.
pub fn health_ask(name: &str, bound: Duration) -> Result<String, HealthAskError> {
    let address = SocketAddr::from_abstract_name(name)?;
    let (sender, line) = mpsc::channel();
    // A thread, because std cannot bound a connect, which waits while the listener's queue is full. Past the bound it is
    // left behind: the command that asks is about to exit.
    thread::Builder::new().spawn(move || sender.send(read_line(&address)))?;
    line.recv_timeout(bound).unwrap_or(Err(HealthAskError::NoAnswer))
}

fn read_line(address: &SocketAddr) -> Result<String, HealthAskError> {
    let stream = net::UnixStream::connect_addr(address).map_err(|error| match error.kind() {
        io::ErrorKind::ConnectionRefused => HealthAskError::NotRunning,
        _ => HealthAskError::Io(error),
    })?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    line.strip_suffix('\n').map(str::to_owned).ok_or(HealthAskError::Closed)
}

/// Registers handlers for `SIGTERM` and `SIGINT`. The future completes at the first signal since then.
pub fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

impl Listener for UnixListener {
    type Io = UnixStream;

    async fn accept(&mut self) -> io::Result<UnixStream> {
        let (stream, _) = UnixListener::accept(self).await?;
        Ok(stream)
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod linux_tests;
