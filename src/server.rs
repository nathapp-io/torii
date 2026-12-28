//! The accept loop. It owns the connection tasks, so that a shutdown can end the
//! ones still running and know that their replies have been dropped.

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

/// What holds the connections of a port that whoever can reach it may fill.
#[derive(Clone, Copy)]
pub(crate) struct Bounds {
    /// Open at once. Further ones wait in the system's queue, where they take
    /// no descriptor.
    pub connections: usize,
    /// For a request's headers to arrive, also the next one's on a connection
    /// that is kept open.
    pub head: Duration,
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
    let slots = bounds.map(|bounds| Arc::new(Semaphore::new(bounds.connections)));
    let head = bounds.map(|bounds| bounds.head);
    let mut connections = JoinSet::new();
    let mut stop = pin!(turned_true(stopped.clone()));
    loop {
        tokio::select! {
            () = &mut stop => break,
            (io, address, slot) = accept(&mut listener, slots.as_ref()) => {
                let served = connection(io, app(address), stopped.clone(), head);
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

/// The next connection, taken only when there is a slot for it.
async fn accept<L: Listener>(
    listener: &mut L,
    slots: Option<&Arc<Semaphore>>,
) -> (L::Io, L::Addr, Option<OwnedSemaphorePermit>) {
    let slot = match slots {
        // An error means the slots were closed, which nothing does.
        Some(slots) => slots.clone().acquire_owned().await.ok(),
        None => None,
    };
    let (io, address) = listener.accept().await;
    (io, address, slot)
}

async fn connection(
    io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    app: Router,
    stopped: watch::Receiver<bool>,
    head: Option<Duration>,
) {
    let service = TowerToHyperService::new(app);
    let mut builder = http1::Builder::new();
    // Without a timer hyper waits for headers for as long as it takes.
    if let Some(head) = head {
        builder.timer(TokioTimer::new()).header_read_timeout(head);
    }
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
