//! Forwarding a request, and having the keys checked that it was refused with.

use super::Refusal;
use super::attempt::{self, Outbound};
use super::body::RequestBody;
use crate::AppState;
use crate::revoked;

/// `attempt::run`. The checks run in the background: no caller waits for one.
pub(super) async fn run(
    state: &AppState,
    outbound: &Outbound<'_>,
    body: RequestBody,
    attempts: &mut u32,
) -> Result<(reqwest::Response, i64), Refusal> {
    let mut refused = Vec::new();
    let reply = attempt::run(state, outbound, body, attempts, &mut refused).await;
    // Only now, when the accounts rest for what this request met: a check that
    // finds a key good ends that.
    if outbound.provider.disable_revoked {
        for taken in refused {
            if state.pool.due_for_check(taken) {
                let provider = outbound.provider.id.clone();
                tokio::spawn(revoked::check(state.clone(), provider, taken.id));
            }
        }
    }
    reply
}
