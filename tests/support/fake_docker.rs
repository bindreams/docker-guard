//! Docker as a table of stated answers.

use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll, ready};

use docker_guard::docker::{Docker, DockerError, DockerRequest, ReplyBody};
use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame};
use hyper::{Method, Response};
use tokio::sync::{mpsc, oneshot};

pub type Headers = Vec<(&'static str, &'static str)>;
pub type Feed = mpsc::UnboundedSender<Result<Bytes, DockerError>>;

/// `Reply` and `Unreachable` answer every request they are stated for; `Open` and `Never` answer one.
pub enum Answer {
    Reply {
        status: u16,
        headers: Headers,
        chunks: Vec<Bytes>,
    },
    /// The body stays open while the test holds its [`Feed`]. Made by [`Answer::open`].
    Open {
        status: u16,
        headers: Headers,
        feed: mpsc::UnboundedReceiver<Result<Bytes, DockerError>>,
        in_use: oneshot::Sender<()>,
    },
    /// Made by [`Answer::never`].
    Never {
        in_use: oneshot::Sender<()>,
    },
    Unreachable,
}

/// Completes when the proxy has dropped the reply body or the pending `send`.
pub struct Dropped(oneshot::Receiver<()>);

impl Future for Dropped {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        Pin::new(&mut self.0).poll(context).map(drop)
    }
}

impl Answer {
    pub fn open(status: u16, headers: Headers) -> (Answer, Feed, Dropped) {
        let (sender, feed) = mpsc::unbounded_channel();
        let (in_use, dropped) = oneshot::channel();
        let answer = Answer::Open {
            status,
            headers,
            feed,
            in_use,
        };
        (answer, sender, Dropped(dropped))
    }

    pub fn never() -> (Answer, Dropped) {
        let (in_use, dropped) = oneshot::channel();
        (Answer::Never { in_use }, Dropped(dropped))
    }
}

pub struct FakeDocker {
    answers: Mutex<Vec<(Method, String, Answer)>>,
    received: Mutex<Vec<DockerRequest>>,
}

impl FakeDocker {
    pub fn new(answers: impl IntoIterator<Item = (Method, &'static str, Answer)>) -> FakeDocker {
        let answers = answers
            .into_iter()
            .map(|(method, target, answer)| (method, target.to_owned(), answer));
        FakeDocker {
            answers: Mutex::new(answers.collect()),
            received: Mutex::default(),
        }
    }

    /// Every request so far, in order.
    pub fn received(&self) -> Vec<DockerRequest> {
        self.received.lock().unwrap().clone()
    }

    fn answer(&self, request: &DockerRequest) -> Answer {
        let mut answers = self.answers.lock().unwrap();
        let stated = answers
            .iter()
            .position(|(method, target, _)| (method, target) == (&request.method, &request.target));
        let Some(index) = stated else {
            return Answer::Reply {
                status: 500,
                headers: vec![],
                chunks: vec![],
            };
        };
        match &answers[index].2 {
            Answer::Reply {
                status,
                headers,
                chunks,
            } => Answer::Reply {
                status: *status,
                headers: headers.clone(),
                chunks: chunks.clone(),
            },
            Answer::Unreachable => Answer::Unreachable,
            Answer::Open { .. } | Answer::Never { .. } => answers.remove(index).2,
        }
    }
}

impl Docker for FakeDocker {
    async fn send(&self, request: DockerRequest) -> Result<Response<ReplyBody>, DockerError> {
        let answer = self.answer(&request);
        self.received.lock().unwrap().push(request);
        match answer {
            Answer::Reply {
                status,
                headers,
                chunks,
            } => {
                let (sender, feed) = mpsc::unbounded_channel();
                for chunk in chunks {
                    sender.send(Ok(chunk)).unwrap();
                }
                Ok(response(status, &headers, FedBody { feed, _in_use: None }))
            }
            Answer::Open {
                status,
                headers,
                feed,
                in_use,
            } => {
                let body = FedBody {
                    feed,
                    _in_use: Some(in_use),
                };
                Ok(response(status, &headers, body))
            }
            Answer::Never { in_use } => {
                let _in_use = in_use;
                std::future::pending().await
            }
            Answer::Unreachable => Err(DockerError::Connect {
                socket: PathBuf::from("/fake/docker.sock"),
                source: io::ErrorKind::ConnectionRefused.into(),
            }),
        }
    }
}

fn response(status: u16, headers: &[(&str, &str)], body: FedBody) -> Response<ReplyBody> {
    let head = headers
        .iter()
        .fold(Response::builder().status(status), |head, (name, value)| {
            head.header(*name, *value)
        });
    head.body(body.boxed()).unwrap()
}

/// Ends when its feed's sender is gone.
struct FedBody {
    feed: mpsc::UnboundedReceiver<Result<Bytes, DockerError>>,
    _in_use: Option<oneshot::Sender<()>>,
}

impl Body for FedBody {
    type Data = Bytes;
    type Error = DockerError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, DockerError>>> {
        let chunk = ready!(self.feed.poll_recv(context));
        Poll::Ready(chunk.map(|chunk| chunk.map(Frame::data)))
    }
}
