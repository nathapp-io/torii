//! When a request is sent once more to the account that failed it.

use std::sync::Arc;
use std::time::Duration;

use super::attempt::report;
use crate::AppState;
use crate::config::ProviderConfig;
use crate::pool::{Outcome, Taken};

/// The longest wait a provider may ask for. Past it the next account is of more
/// help.
const LONGEST_ASKED: Duration = Duration::from_secs(10);

/// The wait before each further try of a request on the same account. They are
/// for the whole request: with several accounts, a later one is tried once when
/// the earlier ones took them all.
#[derive(Clone, Debug)]
pub struct Retries(pub Arc<[Duration]>);

impl Default for Retries {
    fn default() -> Retries {
        Retries(Arc::new([1, 2].map(Duration::from_secs)))
    }
}

/// Those that one request has left.
pub(super) struct Left<'a>(std::slice::Iter<'a, Duration>);

impl Retries {
    pub(super) fn all(&self) -> Left<'_> {
        Left(self.0.iter())
    }
}

impl Left<'_> {
    /// Takes one, and waits for as long as it says, or as the provider `asked`
    /// for. Whether the account may then be tried again: nobody has disabled it
    /// meanwhile, or given the provider another address. Its secret is to be
    /// read anew.
    pub(super) async fn wait(
        &mut self,
        state: &AppState,
        provider: &ProviderConfig,
        account_id: i64,
        asked: Option<Duration>,
    ) -> bool {
        if asked.is_some_and(|asked| asked > LONGEST_ASKED) {
            return false;
        }
        let Some(usual) = self.0.next() else {
            return false;
        };
        tokio::time::sleep(asked.unwrap_or(*usual)).await;
        let stored = state.store.account_state(account_id).await;
        matches!(stored, Ok(Some((true, ..)))) && !state.superseded(provider)
    }
}

/// How often a request was sent.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Sends {
    pub(super) count: u32,
    /// Those of them for which there was no connection.
    pub(super) unreached: u32,
}

impl Sends {
    /// Whether a provider may have got the request.
    pub(super) fn may_have_arrived(self) -> bool {
        self.count > self.unreached
    }
}

/// A failure of an account that a further try may still make good. If none
/// does, also because the caller leaves, the account rests for it.
pub(super) struct Unsettled<'a> {
    state: &'a AppState,
    provider: &'a ProviderConfig,
    taken: Option<Taken>,
}

impl<'a> Unsettled<'a> {
    pub(super) fn new(
        state: &'a AppState,
        provider: &'a ProviderConfig,
        taken: Taken,
    ) -> Unsettled<'a> {
        Unsettled {
            state,
            provider,
            taken: Some(taken),
        }
    }

    /// What came of a later try says how the account is.
    pub(super) fn settle(mut self) {
        self.taken = None;
    }
}

impl Drop for Unsettled<'_> {
    fn drop(&mut self) {
        if let Some(taken) = self.taken {
            report(self.state, self.provider, taken, &Outcome::Transient);
        }
    }
}
