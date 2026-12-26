//! The accept loop. It owns the connection tasks, so that a shutdown can end the
//! ones still running and know that their replies have been dropped.

use std::pin::pin;

use axum::Router;
use axum::serve::Listener;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::task::JoinSet;

/// Serves connections until `stopped` turns true, then accepts no more and lets
/// the requests in flight finish. When `expired` turns true those still running
/// are dropped. Every connection task has ended when this returns.
pub(crate) async fn run<L: Listener>(
    mut listener: L,
    app: impl Fn(L::Addr) -> Router,
    stopped: watch::Receiver<bool>,
    expired: watch::Receiver<bool>,
) {
    let mut connections = JoinSet::new();
    let mut stop = pin!(turned_true(stopped.clone()));
    loop {
        tokio::select! {
            () = &mut stop => break,
            (io, address) = listener.accept() => {
                connections.spawn(connection(io, app(address), stopped.clone()));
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

async fn connection(
    io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    app: Router,
    stopped: watch::Receiver<bool>,
) {
    let service = TowerToHyperService::new(app);
    let mut served = pin!(http1::Builder::new().serve_connection(TokioIo::new(io), service));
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
