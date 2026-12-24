use std::io;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::accept::{AcceptOutcome, Listener};
use crate::health::HealthAskError;

pub fn accept_outcome(error: &io::Error) -> AcceptOutcome {
    AcceptOutcome::of_kind(error.kind())
}

/// There is none on this platform.
pub enum Stream {}

/// There is none on this platform.
pub enum HealthListener {}

pub async fn connect(_socket: &Path) -> io::Result<Stream> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn health_listen(_name: &str) -> io::Result<HealthListener> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn health_line(_name: &str, _bound: Duration) -> Result<String, HealthAskError> {
    Err(HealthAskError::Io(io::ErrorKind::Unsupported.into()))
}

pub fn stop_signal() -> io::Result<std::future::Pending<()>> {
    Err(io::ErrorKind::Unsupported.into())
}

impl Listener for HealthListener {
    type Io = Stream;

    async fn accept(&mut self) -> io::Result<Stream> {
        match *self {}
    }
}

impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, _: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }
}

impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        match *self {}
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }
}
