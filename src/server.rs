//! The accept loop. It owns the connection tasks, so that a shutdown can end the
//! ones still running and know that their replies have been dropped.

mod unread;

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::serve::Listener;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use unread::Unread;

/// How often at most a full port is logged.
const SAID_EVERY: Duration = Duration::from_secs(60);

/// The most that is kept of a request's head before it ends, and of a body at a
/// time. Far more than clients send, as anybody who reaches the port can have
/// this much kept on every connection.
const HEAD_BYTES: usize = 64 * 1024;

/// What holds the connections of a port that whoever can reach it may fill.
#[derive(Clone, Copy)]
pub(crate) struct Bounds {
    /// Its name in the log.
    pub port: &'static str,
    /// Open at once. Further ones wait in the system's queue, where they take
    /// no descriptor.
    pub connections: usize,
    /// For a request's headers to arrive, also the next one's on a connection
    /// that is kept open.
    pub head: Duration,
    /// For a caller to take some of its reply, once the system holds no more
    /// for it.
    pub unread: Duration,
}

/// The bounds of the port callers use, for a process that may have `descriptors`
/// open. A request in flight takes two. The rest is for the connections kept to
/// providers, the database, the web UI and the operator's commands.
pub(crate) fn for_callers(descriptors: Option<u64>) -> Bounds {
    // What launchd gives, for when the limit cannot be read.
    let quarter = descriptors.unwrap_or(256) / 4;
    Bounds {
        port: "callers",
        connections: quarter.clamp(16, 4096) as usize,
        // Longer than clients and proxies commonly keep a connection for its
        // next request, so that they close it first and none is lost.
        head: Duration::from_secs(120),
        unread: Duration::from_secs(600),
    }
}

/// How many descriptors this process may have open.
pub(crate) fn descriptor_limit() -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: it is given a whole `rlimit` of this frame.
    let read = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    (read == 0).then_some(limit.rlim_cur)
}

/// Serves connections until `stopped` turns true, then accepts no more and lets
/// the requests in flight finish. When `expired` turns true those still running
/// are dropped. Every connection task has ended when this returns.
pub(crate) async fn run<L: Listener>(
    mut listener: L,
    app: impl Fn(L::Addr) -> Router,
    stopped: watch::Receiver<bool>,
    expired: watch::Receiver<bool>,
    bounds: Option<Bounds>,
) {
    let mut slots = bounds.map(Slots::new);
    let mut connections = JoinSet::new();
    let mut stop = pin!(turned_true(stopped.clone()));
    loop {
        tokio::select! {
            () = &mut stop => break,
            (io, address, slot) = accept(&mut listener, slots.as_mut()) => {
                let served = connection(io, app(address), stopped.clone(), bounds);
                connections.spawn(async move {
                    served.await;
                    // Only now is the socket closed.
                    drop(slot);
                });
            }
            // Ended tasks are collected as they go.
            Some(_) = connections.join_next() => {}
        }
    }
    drop(listener);
    tokio::select! {
        () = async { while connections.join_next().await.is_some() {} } => {}
        // Aborts and waits, so what a task held is dropped before the return.
        () = turned_true(expired) => connections.shutdown().await,
    }
}

/// The connections a port may still take.
struct Slots {
    bounds: Bounds,
    free: Arc<Semaphore>,
    full: Full,
}

impl Slots {
    fn new(bounds: Bounds) -> Slots {
        Slots {
            bounds,
            free: Arc::new(Semaphore::new(bounds.connections)),
            full: Full::default(),
        }
    }

    /// Waits for a slot. Dropping the wait loses nothing.
    async fn take(&mut self) -> Option<OwnedSemaphorePermit> {
        if let Ok(slot) = self.free.clone().try_acquire_owned() {
            return Some(slot);
        }
        if self.full.say(Instant::now()) {
            let Bounds {
                port, connections, ..
            } = self.bounds;
            tracing::warn!(
                port,
                connections,
                "every connection is in use; further ones will wait"
            );
        }
        // An error means the slots were closed, which nothing does.
        self.free.clone().acquire_owned().await.ok()
    }
}

/// When a full port was last logged.
#[derive(Default)]
struct Full(Option<Instant>);

impl Full {
    /// Whether to log it now, which then counts as done.
    fn say(&mut self, now: Instant) -> bool {
        let due = self.0.is_none_or(|last| now - last >= SAID_EVERY);
        if due {
            self.0 = Some(now);
        }
        due
    }
}

/// The next connection, taken only when there is a slot for it.
async fn accept<L: Listener>(
    listener: &mut L,
    slots: Option<&mut Slots>,
) -> (L::Io, L::Addr, Option<OwnedSemaphorePermit>) {
    let slot = match slots {
        Some(slots) => slots.take().await,
        None => None,
    };
    let (io, address) = listener.accept().await;
    (io, address, slot)
}

async fn connection(
    io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    app: Router,
    stopped: watch::Receiver<bool>,
    bounds: Option<Bounds>,
) {
    let service = TowerToHyperService::new(app);
    let mut builder = http1::Builder::new();
    // Without a timer hyper waits for headers for as long as it takes.
    if let Some(bounds) = bounds {
        builder
            .timer(TokioTimer::new())
            .header_read_timeout(bounds.head)
            .max_buf_size(HEAD_BYTES);
    }
    let io = Unread::new(io, bounds.map(|bounds| bounds.unread));
    let mut served = pin!(builder.serve_connection(TokioIo::new(io), service));
    // A connection's error is the caller's business, and is not logged.
    tokio::select! {
        _ = served.as_mut() => {}
        () = turned_true(stopped) => {
            served.as_mut().graceful_shutdown();
            let _ = served.await;
        }
    }
}

pub(crate) async fn turned_true(mut value: watch::Receiver<bool>) {
    // An error means the sender is gone, which also ends the wait.
    let _ = value.wait_for(|value| *value).await;
}

#[cfg(test)]
mod tests;
