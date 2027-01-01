//! A real HTTP server that records what it received and answers from a queue.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use futures_util::{StreamExt, stream};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// One scripted reply.
pub struct Canned {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub chunks: Vec<Vec<u8>>,
    /// Waited before every chunk but the first, and before a dropped connection.
    pub chunk_delay: Duration,
}

impl Canned {
    pub fn new(status: u16, headers: &[(&str, &str)], chunks: Vec<Vec<u8>>) -> Self {
        Canned {
            status,
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            chunks,
            chunk_delay: Duration::ZERO,
        }
    }

    pub fn delayed(mut self, chunk_delay: Duration) -> Self {
        self.chunk_delay = chunk_delay;
        self
    }
}

/// One request exactly as received. Headers keep arrival order within a name.
#[derive(Clone)]
pub struct Seen {
    pub method: String,
    pub path_and_query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

struct Script {
    reply: Canned,
    header_delay: Duration,
    /// Waited for before the status line, when there is one.
    release: Option<oneshot::Receiver<()>>,
    /// Waited for before the second chunk, when there is one.
    resume: Option<oneshot::Receiver<()>>,
    ending: Ending,
}

/// What follows the last chunk.
#[derive(Clone, Copy, PartialEq)]
enum Ending {
    End,
    Drop,
    Hang,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<VecDeque<Script>>,
    seen: Mutex<Vec<Seen>>,
    abandoned: Arc<AtomicUsize>,
}

pub struct FakeUpstream {
    pub addr: SocketAddr,
    shared: Arc<Shared>,
}

impl FakeUpstream {
    pub async fn start() -> Self {
        FakeUpstream::start_on(([127, 0, 0, 1], 0).into()).await
    }

    /// `start` on an address that the test chose.
    pub async fn start_on(address: SocketAddr) -> Self {
        let shared = Arc::new(Shared::default());
        let app = Router::new().fallback(answer).with_state(shared.clone());
        let listener = TcpListener::bind(address).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        FakeUpstream { addr, shared }
    }

    pub fn enqueue(&self, c: Canned) {
        self.push(c, Duration::ZERO, Ending::End);
    }

    /// Stalls for `header_delay` before sending the status line.
    pub fn enqueue_stalled(&self, c: Canned, header_delay: Duration) {
        self.push(c, header_delay, Ending::End);
    }

    /// Sends nothing until the test releases the reply.
    pub fn enqueue_held(&self, c: Canned) -> oneshot::Sender<()> {
        let (release, released) = oneshot::channel();
        self.shared.queue.lock().unwrap().push_back(Script {
            reply: c,
            header_delay: Duration::ZERO,
            release: Some(released),
            resume: None,
            ending: Ending::End,
        });
        release
    }

    /// Sends the first chunk, and the rest once the test resumes the reply.
    pub fn enqueue_paused(&self, c: Canned) -> oneshot::Sender<()> {
        let (resume, resumed) = oneshot::channel();
        self.shared.queue.lock().unwrap().push_back(Script {
            reply: c,
            header_delay: Duration::ZERO,
            release: None,
            resume: Some(resumed),
            ending: Ending::End,
        });
        resume
    }

    /// Sends the chunks, then drops the connection without ending the body.
    pub fn enqueue_truncated(&self, c: Canned) {
        self.push(c, Duration::ZERO, Ending::Drop);
    }

    /// Sends the chunks, then nothing, leaving the body open.
    pub fn enqueue_hanging(&self, c: Canned) {
        self.push(c, Duration::ZERO, Ending::Hang);
    }

    /// How many hanging replies the other side has closed the connection on.
    pub fn abandoned(&self) -> usize {
        self.shared.abandoned.load(Ordering::SeqCst)
    }

    fn push(&self, reply: Canned, header_delay: Duration, ending: Ending) {
        self.shared.queue.lock().unwrap().push_back(Script {
            reply,
            header_delay,
            release: None,
            resume: None,
            ending,
        });
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.shared.seen.lock().unwrap().clone()
    }
}

async fn answer(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    // An upload the gateway abandons is not recorded.
    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
        return Response::new(Body::empty());
    };
    shared.seen.lock().unwrap().push(Seen {
        method: head.method.to_string(),
        path_and_query: head.uri.path_and_query().unwrap().to_string(),
        headers: head
            .headers
            .iter()
            .map(|(n, v)| {
                (
                    n.to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect(),
        body: body.to_vec(),
    });
    let script = shared.queue.lock().unwrap().pop_front();
    match script {
        Some(script) => scripted(script, shared.abandoned.clone()).await,
        None => Response::new(Body::empty()),
    }
}

/// Counts itself when the server drops the body that holds it.
struct Abandoned(Arc<AtomicUsize>);

impl Drop for Abandoned {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

async fn scripted(script: Script, abandoned: Arc<AtomicUsize>) -> Response {
    let Script {
        reply,
        header_delay,
        release,
        mut resume,
        ending,
    } = script;
    tokio::time::sleep(header_delay).await;
    if let Some(release) = release {
        // A test that is over has dropped its end.
        let _ = release.await;
    }
    let delay = reply.chunk_delay;
    let mut parts: Vec<Option<Vec<u8>>> = reply.chunks.into_iter().map(Some).collect();
    if ending == Ending::Drop {
        parts.push(None);
    }
    let body = stream::iter(parts.into_iter().enumerate()).then(move |(index, part)| {
        let resume = if index > 0 { resume.take() } else { None };
        async move {
            if let Some(resume) = resume {
                // A test that is over has dropped its end.
                let _ = resume.await;
            }
            if index > 0 {
                tokio::time::sleep(delay).await;
            }
            part.map(Bytes::from)
                .ok_or_else(|| std::io::Error::other("scripted drop"))
        }
    });
    let body = if ending == Ending::Hang {
        let guard = Abandoned(abandoned);
        let silence = stream::once(async move {
            let _guard = guard;
            std::future::pending().await
        });
        Body::from_stream(body.chain(silence))
    } else {
        Body::from_stream(body)
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::from_u16(reply.status).unwrap();
    for (name, value) in reply.headers {
        response.headers_mut().append(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(&value).unwrap(),
        );
    }
    response
}
