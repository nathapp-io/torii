//! Finding the caller's key.

use std::net::IpAddr;

use axum::http::HeaderMap;
use tokio::time::Instant;

use super::Refusal;
use super::slowdown::DELAY;
use crate::AppState;
use crate::auth::{KeyHeader, extract_caller_key, is_gateway_key};
use crate::refusals::Reason;
use crate::store::{FoundKey, StoreError};
use crate::wire::GatewayErrorKind;

/// Why there is no key to go on with.
pub(super) enum Denied {
    /// The caller is told the same in each case. The operator may see which key
    /// it was, if it is one, and why.
    Key(Option<i64>, Reason),
    Store(StoreError),
}

impl From<Denied> for Refusal {
    fn from(denied: Denied) -> Refusal {
        match denied {
            Denied::Key(..) => Refusal::new(GatewayErrorKind::Unauthorized, "invalid gateway key"),
            Denied::Store(error) => error.into(),
        }
    }
}

/// An unknown key, a disabled or expired one, one of a disabled project and a
/// missing one get the same answer.
pub(super) async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(FoundKey, KeyHeader), Denied> {
    let unknown = || Denied::Key(None, Reason::UnknownKey);
    // Checked before the database is asked, so that garbage costs no read.
    let presented = extract_caller_key(headers)
        .filter(|presented| is_gateway_key(&presented.secret))
        .ok_or_else(unknown)?;
    let found = state.store.find_key(&presented.secret).await;
    let found = found.map_err(Denied::Store)?.ok_or_else(unknown)?;
    let denied = |reason| Err(Denied::Key(Some(found.key.id), reason));
    if !found.key.enabled || !found.project.enabled {
        return denied(Reason::Disabled);
    }
    if found.expires_at.is_some_and(|at| at <= state.clock.now()) {
        return denied(Reason::Expired);
    }
    Ok((found, presented.header))
}

/// Delays the refusal of an address that keeps failing, unless many already
/// wait for it. A good key never waits.
pub(super) async fn slow_down(state: &AppState, address: IpAddr) {
    if state.slowdown.failed(address, Instant::now())
        && let Some(_waiting) = state.slowdown.wait(address)
    {
        tokio::time::sleep(DELAY).await;
    }
}
