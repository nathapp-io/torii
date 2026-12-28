//! The phases of a stop, and the probe callers use to see them.

use std::sync::atomic::{AtomicU8, Ordering};

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::Gateway;

/// Where a stop of the gateway has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Phase {
    /// The gateway takes connections and serves requests as usual.
    Serving = 0,
    /// A signal arrived: connections are still taken and requests served, and
    /// every reply says to close the connection.
    Leaving = 1,
    /// The listening port is closed; replies in flight go on until they end
    /// or their time is up.
    Finishing = 2,
}

impl Phase {
    fn of(byte: u8) -> Phase {
        match byte {
            1 => Phase::Leaving,
            2 => Phase::Finishing,
            _ => Phase::Serving,
        }
    }
}

/// The phase the gateway is in, shared by the code that moves a stop along
/// and the handlers that answer for it.
#[derive(Debug, Default)]
pub(crate) struct Stopping(AtomicU8);

impl Stopping {
    pub(crate) fn phase(&self) -> Phase {
        Phase::of(self.0.load(Ordering::Acquire))
    }

    /// The first signal has arrived.
    pub(crate) fn leave(&self) {
        self.0.store(Phase::Leaving as u8, Ordering::Release);
    }

    /// New connections stop being taken.
    pub(crate) fn finish(&self) {
        self.0.store(Phase::Finishing as u8, Ordering::Release);
    }
}

/// `GET /readyz`. It needs no key and reads nothing but the phase, so it keeps
/// answering while the database is away.
pub(crate) async fn readyz(State(gateway): State<Gateway>) -> Response {
    match gateway.stopping().phase() {
        Phase::Serving => (StatusCode::OK, "ready").into_response(),
        Phase::Leaving | Phase::Finishing => {
            (StatusCode::SERVICE_UNAVAILABLE, "stopping").into_response()
        }
    }
}

/// Tells a caller to close its connection after a reply sent once the gateway
/// is leaving, so that it opens the next one where the load balancer sends it.
pub(crate) async fn close_after_leaving(
    State(gateway): State<Gateway>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    if gateway.stopping().phase() != Phase::Serving {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}
