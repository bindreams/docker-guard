//! A listener as a queue of stated `accept` results.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use docker_guard::accept::Listener;
use tokio::io::DuplexStream;
use tokio::sync::mpsc;

/// How much of a connection's data waits in each direction.
const PIPE: usize = 64 * 1024;

pub struct QueueListener {
    queue: mpsc::UnboundedReceiver<io::Result<DuplexStream>>,
    record: Arc<Record>,
}

#[derive(Default)]
struct Record {
    flag: AtomicBool,
    calls: Mutex<Vec<bool>>,
}

/// The test's end of a [`QueueListener`].
pub struct Arrivals {
    queue: mpsc::UnboundedSender<io::Result<DuplexStream>>,
    record: Arc<Record>,
}

pub fn listener() -> (QueueListener, Arrivals) {
    let (sender, queue) = mpsc::unbounded_channel();
    let record = Arc::new(Record::default());
    let arrivals = Arrivals {
        queue: sender,
        record: Arc::clone(&record),
    };
    (QueueListener { queue, record }, arrivals)
}

impl Arrivals {
    /// Queues a connection and returns the client's end.
    pub fn connect(&self) -> DuplexStream {
        let (client, server) = tokio::io::duplex(PIPE);
        // A proxy that has ended drops the server's end, which the client reads as end-of-file.
        let _ = self.queue.send(Ok(server));
        client
    }

    pub fn fail(&self, error: io::Error) {
        self.queue.send(Err(error)).expect("the proxy is accepting");
    }

    /// From now on calls of `accept` are recorded as `true`.
    pub fn set_flag(&self) {
        self.record.flag.store(true, Ordering::SeqCst);
    }

    /// Every call of `accept` so far.
    pub fn calls(&self) -> Vec<bool> {
        self.record.calls.lock().unwrap().clone()
    }
}

impl Listener for QueueListener {
    type Io = DuplexStream;

    async fn accept(&mut self) -> io::Result<DuplexStream> {
        let flag = self.record.flag.load(Ordering::SeqCst);
        self.record.calls.lock().unwrap().push(flag);
        match self.queue.recv().await {
            Some(result) => result,
            None => std::future::pending().await,
        }
    }
}
