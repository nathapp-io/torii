//! Which of a provider's accounts to try, and what each reply says about the one
//! that was used.

mod affinity;
mod choice;
mod cooling;
mod doubt;
mod failures;
mod quota;
mod shared;
mod written;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use axum::http::StatusCode;
use axum::http::header::{self, HeaderMap};

use crate::clock::{Clock, SystemClock};
use crate::store::{Account, Store, StoreError, log_unbound};
use affinity::{Affinity, MAX_ENTRIES};
pub use affinity::{SessionKey, session_key};
pub use choice::Choice;
use choice::Standing;
use cooling::{Cooling, MAX_COOLDOWN, TRANSIENT_COOLDOWN};
pub use cooling::{CoolingReason, Taken};
pub use doubt::{CHECK_EVERY, Doubt};
use failures::Failures;
pub use quota::Full;
use shared::Shared;
use written::Written;

const RETRY_AFTER_MS: &str = "retry-after-ms";
/// How long `torii status` and a stop wait for the bindings this instance is
/// still writing.
pub const SETTLE_WAIT: Duration = Duration::from_secs(1);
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
pub(crate) fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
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

/// Cooling state lives in memory. Session bindings live in the database on
/// PostgreSQL, where every instance sees them, and in memory on SQLite. No
/// reply to a caller disables an account; see `revoked` for what can.
pub struct Pool {
    store: Store,
    clock: Arc<dyn Clock>,
    cooling: Mutex<HashMap<i64, Cooling>>,
    affinity: Mutex<Affinity>,
    /// By provider, the account that requests bound to none go to first, where
    /// the emptiest is asked for.
    preferred: Mutex<HashMap<String, i64>>,
    /// The bindings on PostgreSQL, which the other instances share.
    shared: Option<Arc<Shared>>,
    written: Mutex<Written>,
}

impl Pool {
    pub fn new(store: Store, clock: Arc<dyn Clock>) -> Pool {
        let shared = store
            .shared_sessions()
            .map(|sessions| Arc::new(Shared::new(sessions)));
        Pool {
            store,
            clock,
            cooling: Mutex::new(HashMap::new()),
            affinity: Mutex::new(Affinity::new(MAX_ENTRIES)),
            preferred: Mutex::default(),
            shared,
            written: Mutex::default(),
        }
    }

    /// The provider's enabled accounts, in the order to try them: those that
    /// neither rest nor are full in position order, or the emptiest first where
    /// `choice` asks for that; then the resting ones, the soonest to end first;
    /// then the full ones. Resting and being full are preferences, so that a
    /// caller always gets a reply from the provider while it has an enabled
    /// account. The account `bound` is bound to goes first, unless it rests or
    /// is full.
    pub async fn candidates(
        &self,
        provider: &str,
        choice: Choice,
        bound: Option<i64>,
    ) -> Result<Vec<Account>, StoreError> {
        let mut accounts = self.store.list_accounts(Some(provider)).await?;
        self.forget_disabled(&accounts);
        accounts.retain(|account| account.enabled);
        let ready = self.order(provider, choice, &mut accounts);
        let followed = accounts[..ready]
            .iter()
            .position(|account| Some(account.id) == bound);
        if let Some(index) = followed {
            accounts[..=index].rotate_right(1);
        }
        Ok(accounts)
    }

    /// The account the conversation is bound to, if any: on PostgreSQL the one
    /// this instance is writing, else the row the database holds.
    pub async fn bound(&self, provider: &str, session: &SessionKey) -> Option<i64> {
        let now = self.clock.now();
        let Some(shared) = &self.shared else {
            return self.affinity().get(provider, session, now);
        };
        match shared.bound(provider, session, now).await {
            Ok(bound) => bound,
            // A conversation whose row cannot be read goes on as one with none.
            Err(error) => {
                log_unbound(provider, &error);
                None
            }
        }
    }

    /// Remembers that the account answered the session, as `read` and the row
    /// allow. The clock is read now: that time is the one the write is stamped
    /// with, however late it runs.
    pub fn bind(&self, provider: &str, session: &SessionKey, read: Option<i64>, account_id: i64) {
        let now = self.clock.now();
        match &self.shared {
            None => self.affinity().bind(provider, session, account_id, now),
            Some(shared) => shared.bind(provider, session, read, account_id, now),
        }
    }

    /// Waits until every write of a binding this instance has begun has ended;
    /// false when `within` ran out first. Always true on SQLite, which writes a
    /// binding as it is made.
    pub async fn settled(&self, within: Duration) -> bool {
        match &self.shared {
            None => true,
            Some(shared) => shared.settled(within).await,
        }
    }

    /// The number of live sessions bound to each account that has any: those of
    /// every instance on PostgreSQL.
    pub async fn session_counts(&self) -> Result<HashMap<i64, u64>, StoreError> {
        let now = self.clock.now();
        match &self.shared {
            None => Ok(self.affinity().counts(now)),
            Some(shared) => shared.counts(now).await,
        }
    }

    /// How many secrets have been written, for a request to note on arrival.
    pub fn writes(&self) -> u64 {
        self.written().count()
    }

    /// To be called before the account is stored: its secret can be read as
    /// soon as the write commits.
    pub fn note_added(&self, provider: &str, name: &str) {
        self.written().add(provider, name);
    }

    /// `note_added` for a secret that replaces another.
    pub fn note_replaced(&self, account_id: i64) {
        self.written().replace(account_id);
    }

    /// Whether the account was added, or its secret replaced, since `writes`
    /// gave `count`.
    pub fn written_after(&self, account: &Account, count: u64) -> bool {
        self.written().after(account, count)
    }

    fn written(&self) -> MutexGuard<'_, Written> {
        // Nothing that holds it can leave a mark half made.
        self.written.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// To be asked for before the account's secret is read, so that a secret
    /// replaced in between is not taken to be the older one.
    pub fn taken(&self, account_id: i64) -> Taken {
        let cooling = self.cooling();
        let state = cooling.get(&account_id);
        Taken {
            id: account_id,
            clears: state.map_or(0, |state| state.clears),
            quotas: state.map_or(0, |state| state.quotas),
        }
    }

    /// Whether the account is as it was when `taken` was asked for: the
    /// operator has not cleared it since.
    pub fn unchanged(&self, taken: Taken) -> bool {
        self.taken(taken.id).clears == taken.clears
    }

    pub fn report(&self, taken: Taken, outcome: &Outcome) -> Result<(), StoreError> {
        let now = self.clock.now();
        let mut cooling = self.cooling();
        let state = cooling.entry(taken.id).or_default();
        if state.clears != taken.clears {
            return Ok(());
        }
        if !matches!(outcome, Outcome::Ok | Outcome::Other) {
            state.failures = Some(Failures::one_more(state.failures, now));
        }
        if *outcome == Outcome::Ok {
            state.answered = Some(now);
            state.doubt = None;
        }
        match outcome {
            // It was sent before the account ran out.
            Outcome::Ok if state.is_spent_since(taken, now) => {}
            // An account that served a request is healthy, resting or not.
            Outcome::Ok => state.end(),
            Outcome::Quota { retry_after } => state.quota(now, *retry_after),
            Outcome::Transient => {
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
    pub fn confirm_rejected(&self, accounts: &[Taken]) {
        let now = self.clock.now();
        let mut cooling = self.cooling();
        for taken in accounts {
            let state = cooling.entry(taken.id).or_default();
            if state.clears == taken.clears {
                state.strike(now, None, CoolingReason::Rejected);
            }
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

    /// The failures since the account's last good answer.
    pub(crate) fn failures(&self, account_id: i64) -> Option<Failures> {
        self.cooling().get(&account_id)?.failures
    }

    /// Whether the account has answered since it last rested or failed, if it
    /// ever did.
    pub(crate) fn is_proven(&self, account_id: i64) -> bool {
        let cooling = self.cooling();
        cooling
            .get(&account_id)
            .is_none_or(|state| state.until.is_none() && state.failures.is_none())
    }

    /// Forgets the account's cooldown and backoff, and what the requests under
    /// way will say about it: for an account the operator has changed.
    pub fn clear(&self, account_id: i64) {
        let mut cooling = self.cooling();
        let state = cooling.entry(account_id).or_default();
        state.end();
        state.checked = None;
        state.answered = None;
        state.quota = Default::default();
        state.clears += 1;
    }

    fn cooling(&self) -> MutexGuard<'_, HashMap<i64, Cooling>> {
        // The map holds no invariant that a panic elsewhere could break.
        self.cooling.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn preferred(&self) -> MutexGuard<'_, HashMap<String, i64>> {
        // As for `cooling`.
        let preferred = self.preferred.lock();
        preferred.unwrap_or_else(PoisonError::into_inner)
    }

    fn affinity(&self) -> MutexGuard<'_, Affinity> {
        // As for `cooling`.
        self.affinity.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
