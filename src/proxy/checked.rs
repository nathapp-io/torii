//! Forwarding a request, and having the keys checked that it was refused with.

use tokio::runtime::Handle;

use super::Refusal;
use super::attempt::{self, Outbound};
use super::body::RequestBody;
use super::resend::Sends;
use crate::AppState;
use crate::pool::Taken;
use crate::revoked;

/// The accounts that refused the request. Their keys are checked once this is
/// dropped, which is also when the caller leaves before there is a reply.
struct Refused<'a> {
    state: &'a AppState,
    outbound: &'a Outbound<'a>,
    accounts: Vec<Taken>,
}

impl Drop for Refused<'_> {
    fn drop(&mut self) {
        let provider = self.outbound.provider;
        // There is none at the very end of a stop.
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        if !provider.disable_revoked {
            return;
        }
        for taken in self.accounts.drain(..) {
            if self.state.pool.due_for_check(taken) {
                let (state, provider) = (self.state.clone(), provider.id.clone());
                runtime.spawn(revoked::check(state, provider, taken.id));
            }
        }
    }
}

/// `attempt::run`. The checks run in the background: no caller waits for one.
/// They begin after it, when the accounts rest for what this request met, as a
/// check that finds a key good ends that.
pub(super) async fn run(
    state: &AppState,
    outbound: &Outbound<'_>,
    body: RequestBody,
    sends: &mut Sends,
) -> Result<(reqwest::Response, i64), Refusal> {
    let mut refused = Refused {
        state,
        outbound,
        accounts: Vec::new(),
    };
    attempt::run(state, outbound, body, sends, &mut refused.accounts).await
}
