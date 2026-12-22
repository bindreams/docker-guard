//! What a client gets of a reply that is cut.
//!
//! When the body of a reply fails, hyper closes the connection at once and drops what it has not written yet: whole
//! documents that came before the failure, or the head. So the body holds its error back until hyper has flushed.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker, ready};

use hyper::body::{Body, Bytes, Frame, SizeHint};
use hyper::rt::{Read, ReadBufCursor, Write};

use crate::reply::{ClientBody, ReplyError};

/// The flush after which a failed body may end. One connection's stream and the body of its reply share it.
#[derive(Clone, Default)]
pub(super) struct LastFlush(Arc<Mutex<Stage>>);

#[derive(Default)]
enum Stage {
    #[default]
    NotAsked,
    /// The body has failed. Holds the task to wake.
    Asked(Waker),
    Done,
}

impl LastFlush {
    /// `io`, telling the body when it is flushed.
    pub(super) fn io<Io>(&self, io: Io) -> FlushedIo<Io> {
        FlushedIo {
            io,
            flush: self.clone(),
        }
    }

    /// `body`, whose error waits for the flush.
    pub(super) fn body(&self, body: ClientBody) -> HeldBody {
        HeldBody {
            stage: BodyStage::Open(body),
            flush: self.clone(),
        }
    }

    fn poll_done(&self, context: &Context<'_>) -> Poll<()> {
        let mut stage = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Stage::Done = *stage {
            return Poll::Ready(());
        }
        *stage = Stage::Asked(context.waker().clone());
        Poll::Pending
    }

    fn flushed(&self) {
        let mut stage = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Stage::Asked(waker) = &*stage {
            waker.wake_by_ref();
            *stage = Stage::Done;
        }
    }
}

pub(super) struct HeldBody {
    stage: BodyStage,
    flush: LastFlush,
}

enum BodyStage {
    Open(ClientBody),
    Failed(ReplyError),
}

impl Body for HeldBody {
    type Data = Bytes;
    type Error = ReplyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, ReplyError>>> {
        let error = match &mut self.stage {
            BodyStage::Failed(error) => error.clone(),
            BodyStage::Open(body) => match ready!(Pin::new(body).poll_frame(context)) {
                Some(Err(error)) => {
                    // Drops Docker's body.
                    self.stage = BodyStage::Failed(error.clone());
                    error
                }
                other => return Poll::Ready(other),
            },
        };
        self.flush.poll_done(context).map(|()| Some(Err(error)))
    }

    fn is_end_stream(&self) -> bool {
        match &self.stage {
            BodyStage::Open(body) => body.is_end_stream(),
            BodyStage::Failed(_) => false,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match &self.stage {
            BodyStage::Open(body) => body.size_hint(),
            BodyStage::Failed(_) => SizeHint::default(),
        }
    }
}

pub(super) struct FlushedIo<Io> {
    io: Io,
    flush: LastFlush,
}

impl<Io: Read + Unpin> Read for FlushedIo<Io> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(context, buffer)
    }
}

impl<Io: Write + Unpin> Write for FlushedIo<Io> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(context, bytes)
    }

    /// hyper calls this once it has written all it holds.
    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.io).poll_flush(context))?;
        self.flush.flushed();
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(context)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffers: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(context, buffers)
    }
}
