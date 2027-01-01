//! What torii's own requests with an account's key came to. A caller's request
//! may be at fault for a refusal; one of torii's own is not.

use std::time::{Duration, SystemTime};

use super::cooling::CoolingReason;
use super::failures::Failures;
use super::{Pool, Taken};
use crate::store::Account;

/// A key is checked no more often, whatever the callers send.
pub const CHECK_EVERY: Duration = Duration::from_secs(300);

/// After this long without another, refused checks no longer count: short
/// faults of a provider, days apart, must not add up against an account that no
/// caller needed in between. Longer than any rest, after which a refused key is
/// tried again.
pub(super) const FORGOTTEN_AFTER: Duration = Duration::from_secs(2 * 3600);

/// The refused checks of a key since its last good answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Doubt {
    /// When the first one was.
    pub since: SystemTime,
    pub refused: u32,
    /// The last ones in a row that were a 401.
    pub unauthorized: u32,
}

/// A doubt, and what would make it start anew.
pub(super) struct Held {
    doubt: Doubt,
    last: SystemTime,
    /// Where the key was refused.
    at: u64,
}

impl Pool {
    /// Whether the account's key is to be checked now. Saying yes starts the
    /// next wait, which a success does not end: a caller could otherwise ask
    /// for one check after another.
    pub fn due_for_check(&self, taken: Taken) -> bool {
        let now = self.clock.now();
        let mut cooling = self.cooling();
        let state = cooling.entry(taken.id).or_default();
        // A clock that was set back must not put it off.
        let waits = state
            .checked
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|since| since < CHECK_EVERY);
        if state.clears != taken.clears || waits {
            return false;
        }
        state.checked = Some(now);
        true
    }

    /// The key was accepted, so a rest for a refusal was the request's fault.
    /// Of quota and errors a check says nothing.
    pub fn key_works(&self, taken: Taken) {
        let now = self.clock.now();
        let mut cooling = self.cooling();
        let state = cooling.entry(taken.id).or_default();
        if state.clears != taken.clears {
            return;
        }
        state.doubt = None;
        let refusal = matches!(
            state.reason,
            Some(CoolingReason::Rejected | CoolingReason::KeyRefused)
        );
        if refusal && state.is_cooling(now) {
            state.end();
        }
    }

    /// The key was refused, with a 401 if `unauthorized`. Gives what there is
    /// against it now; `None` when the account was cleared since. `at` stands for
    /// where the key was sent: a refusal elsewhere says nothing of it there.
    pub fn key_refused(&self, taken: Taken, unauthorized: bool, at: u64) -> Option<Doubt> {
        let now = self.clock.now();
        let mut cooling = self.cooling();
        let state = cooling.entry(taken.id).or_default();
        if state.clears != taken.clears {
            return None;
        }
        state.failures = Some(Failures::one_more(state.failures, now));
        let counts = |held: &Held| {
            let since = now.duration_since(held.last).unwrap_or_default();
            held.at == at && since <= FORGOTTEN_AFTER
        };
        let before = state.doubt.take().filter(counts).map(|held| held.doubt);
        let mut doubt = before.unwrap_or(Doubt {
            since: now,
            refused: 0,
            unauthorized: 0,
        });
        doubt.refused = doubt.refused.saturating_add(1);
        doubt.unauthorized = match unauthorized {
            true => doubt.unauthorized.saturating_add(1),
            false => 0,
        };
        let last = now;
        state.doubt = Some(Held { doubt, last, at });
        Some(doubt)
    }

    /// What there is against the key now.
    pub fn doubt(&self, account_id: i64) -> Option<Doubt> {
        let cooling = self.cooling();
        let held = cooling.get(&account_id)?.doubt.as_ref()?;
        Some(held.doubt)
    }

    /// Drops what there is against accounts that are disabled: whoever enables
    /// one wants it to start anew, and may do so through another instance.
    pub(super) fn forget_disabled(&self, accounts: &[Account]) {
        let mut cooling = self.cooling();
        for account in accounts.iter().filter(|account| !account.enabled) {
            if let Some(state) = cooling.get_mut(&account.id) {
                state.doubt = None;
            }
        }
    }

    /// Has other accounts go first for a while.
    pub fn rest_refused(&self, taken: Taken) {
        let now = self.clock.now();
        let mut cooling = self.cooling();
        let state = cooling.entry(taken.id).or_default();
        if state.clears == taken.clears {
            state.strike(now, None, CoolingReason::KeyRefused);
        }
    }

    /// Whether the account gave a caller a good answer at `since` or later.
    pub fn answered_since(&self, account_id: i64, since: SystemTime) -> bool {
        let cooling = self.cooling();
        let answered = cooling.get(&account_id).and_then(|state| state.answered);
        answered.is_some_and(|at| at >= since)
    }
}
