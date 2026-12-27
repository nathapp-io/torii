//! Which of a provider's accounts to try, and what each reply says about the one
//! that was used.

mod affinity;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use axum::http::StatusCode;
use axum::http::header::{self, HeaderMap};

use crate::clock::{Clock, SystemClock};
use crate::store::{Account, Store, StoreError};
use affinity::{Affinity, MAX_ENTRIES};
pub use affinity::{SessionKey, session_key};

const RETRY_AFTER_MS: &str = "retry-after-ms";
/// The first cooldown for a quota reply that names none; it then doubles.
const QUOTA_BASE: Duration = Duration::from_secs(300);
/// No cooldown is longer, whatever the provider asks for.
const MAX_COOLDOWN: Duration = Duration::from_secs(3600);
const TRANSIENT_COOLDOWN: Duration = Duration::from_secs(30);

/// What one attempt says about the account that made it.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Ok,
    Quota { retry_after: Option<Duration> },
    AuthRejected,
    Transient,
    Other,
}

/// Reads a reply's status and headers. `None` is a connect error or a timeout
/// before the headers.
pub fn classify(status: Option<StatusCode>, headers: &HeaderMap) -> Outcome {
    classify_at(status, headers, SystemClock.now())
}

/// `classify`, with the time an HTTP-date `retry-after` is measured from.
pub fn classify_at(status: Option<StatusCode>, headers: &HeaderMap, now: SystemTime) -> Outcome {
    let Some(status) = status else {
        return Outcome::Transient;
    };
    match status.as_u16() {
        200..=399 => Outcome::Ok,
        402 | 429 => Outcome::Quota {
            retry_after: retry_after(headers, now),
        },
        // A 403 is often about the request, so it says nothing of the account.
        401 => Outcome::AuthRejected,
        500..=599 => Outcome::Transient,
        _ => Outcome::Other,
    }
}

/// `retry-after-ms`, else `retry-after` as seconds or a date. A value that is
/// zero, negative, past or unreadable counts as absent.
fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let number = |value: &str| value.trim().parse::<u64>().ok().filter(|&n| n > 0);
    let millis = text(RETRY_AFTER_MS)
        .and_then(number)
        .map(Duration::from_millis);
    millis
        .or_else(|| {
            let value = text(header::RETRY_AFTER.as_str())?;
            number(value).map(Duration::from_secs).or_else(|| {
                let date = httpdate::parse_http_date(value).ok()?;
                let wait = date.duration_since(now).ok();
                wait.filter(|wait| !wait.is_zero())
            })
        })
        .map(|wait| wait.min(MAX_COOLDOWN))
}

/// Why an account is resting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CoolingReason {
    Quota,
    Transient,
    Rejected,
}

#[derive(Default)]
struct Cooling {
    until: Option<SystemTime>,
    /// Of the cooldown that last started.
    reason: Option<CoolingReason>,
    /// Quota outcomes and confirmed rejections since the last success.
    strikes: u32,
}

impl Cooling {
    fn is_cooling(&self, now: SystemTime) -> bool {
        self.until.is_some_and(|until| until > now)
    }

    /// Never shortens a cooldown already running, nor renames it.
    fn cool(&mut self, now: SystemTime, wait: Duration, reason: CoolingReason) {
        if !self.is_cooling(now) {
            self.reason = Some(reason);
        }
        self.until = self.until.max(Some(now + wait));
    }

    /// Cools for `wait`, else for the backoff. An account already cooling is
    /// left alone: requests already in flight must not double the cooldown.
    fn strike(&mut self, now: SystemTime, wait: Option<Duration>, reason: CoolingReason) {
        if self.is_cooling(now) {
            return;
        }
        let backoff = QUOTA_BASE.saturating_mul(2_u32.saturating_pow(self.strikes));
        self.cool(now, wait.unwrap_or(backoff).min(MAX_COOLDOWN), reason);
        self.strikes = self.strikes.saturating_add(1);
    }
}

/// Cooling state and session bindings live in memory and are lost on restart. No reply from a
/// provider disables an account.
pub struct Pool {
    store: Store,
    clock: Arc<dyn Clock>,
    cooling: Mutex<HashMap<i64, Cooling>>,
    affinity: Mutex<Affinity>,
}

impl Pool {
    pub fn new(store: Store, clock: Arc<dyn Clock>) -> Pool {
        Pool {
            store,
            clock,
            cooling: Mutex::new(HashMap::new()),
            affinity: Mutex::new(Affinity::new(MAX_ENTRIES)),
        }
    }

    /// The provider's enabled accounts, in the order to try them: those not
    /// cooling in position order, then the cooling ones, the soonest to end
    /// first. Resting is a preference, so that a caller always gets a reply from
    /// the provider while it has an enabled account. The account `session` is
    /// bound to goes first, unless it is cooling.
    pub async fn candidates(
        &self,
        provider: &str,
        session: Option<&SessionKey>,
    ) -> Result<Vec<Account>, StoreError> {
        let mut accounts = self.store.list_accounts(Some(provider)).await?;
        accounts.retain(|account| account.enabled);
        // `None`, not cooling, sorts first and the sort keeps position order.
        // Cached, so each account's time is read once while the clock runs.
        accounts.sort_by_cached_key(|account| self.cooling_until(account.id));
        let bound = session.and_then(|session| {
            let now = self.clock.now();
            self.affinity().get(provider, session, now)
        });
        let followed = accounts.iter().position(|account| {
            Some(account.id) == bound && self.cooling_until(account.id).is_none()
        });
        if let Some(index) = followed {
            accounts[..=index].rotate_right(1);
        }
        Ok(accounts)
    }

    /// Remembers that the account answered the session.
    pub fn bind(&self, provider: &str, session: &SessionKey, account_id: i64) {
        let now = self.clock.now();
        self.affinity().bind(provider, session, account_id, now);
    }

    /// The number of live sessions bound to each account that has any.
    pub fn session_counts(&self) -> HashMap<i64, u64> {
        let now = self.clock.now();
        self.affinity().counts(now)
    }

    pub fn report(&self, account_id: i64, outcome: &Outcome) -> Result<(), StoreError> {
        let now = self.clock.now();
        match outcome {
            // An account that served a request is healthy, resting or not.
            Outcome::Ok => self.clear(account_id),
            Outcome::Quota { retry_after } => {
                let mut cooling = self.cooling();
                let state = cooling.entry(account_id).or_default();
                state.strike(now, *retry_after, CoolingReason::Quota);
            }
            Outcome::Transient => {
                let mut cooling = self.cooling();
                let state = cooling.entry(account_id).or_default();
                state.cool(now, TRANSIENT_COOLDOWN, CoolingReason::Transient);
            }
            // One refusal may be the request's fault: see `confirm_rejected`.
            Outcome::AuthRejected | Outcome::Other => {}
        }
        Ok(())
    }

    /// Cools accounts that refused a request which another account then served.
    /// Nothing is stored: a caller can provoke such a refusal, so it must not
    /// disable an account for good.
    pub fn confirm_rejected(&self, account_ids: &[i64]) {
        let now = self.clock.now();
        let mut cooling = self.cooling();
        for &id in account_ids {
            let state = cooling.entry(id).or_default();
            state.strike(now, None, CoolingReason::Rejected);
        }
    }

    /// When the account may be used again, if it is cooling now.
    pub fn cooling_until(&self, account_id: i64) -> Option<SystemTime> {
        let now = self.clock.now();
        let cooling = self.cooling();
        let state = cooling.get(&account_id)?;
        state.until.filter(|_| state.is_cooling(now))
    }

    /// Why the account is cooling, if it is now.
    pub fn cooling_reason(&self, account_id: i64) -> Option<CoolingReason> {
        let now = self.clock.now();
        let cooling = self.cooling();
        let state = cooling.get(&account_id)?;
        state.reason.filter(|_| state.is_cooling(now))
    }

    /// Forgets the account's cooldown and backoff.
    pub fn clear(&self, account_id: i64) {
        self.cooling().remove(&account_id);
    }

    fn cooling(&self) -> MutexGuard<'_, HashMap<i64, Cooling>> {
        // The map holds no invariant that a panic elsewhere could break.
        self.cooling.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn affinity(&self) -> MutexGuard<'_, Affinity> {
        // As for `cooling`.
        self.affinity.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
