//! What came of each request that was sent to a provider, by hour and account.
//! The ledger names only the account that served a request in the end, so this
//! is where one shows that fails while another makes up for it.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::time::Instant;

use crate::AppState;
use crate::hourly::{Batch, Hourly, STORED_EVERY, hour_of, oldest};
use crate::pool::Outcome;
use crate::store::{AttemptRow, Store, StoreError};

/// What came of one attempt. The order is part of how two instances store
/// without a deadlock, so a new one goes to the end.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum Came {
    Ok,
    /// The account is out of quota, or sends too much.
    Quota,
    /// Its secret was refused.
    Refused,
    /// A status of 500 or more.
    Error,
    /// The provider was not reached, or did not answer in time.
    NoReply,
    /// Another status of 400 or more, which is about the request.
    Rejected,
    /// The caller left, or its body broke off, before there was a reply.
    Unanswered,
}

impl Came {
    pub(crate) const ALL: [Came; 7] = [
        Came::Ok,
        Came::Quota,
        Came::Refused,
        Came::Error,
        Came::NoReply,
        Came::Rejected,
        Came::Unanswered,
    ];

    /// The name in the database.
    pub fn name(self) -> &'static str {
        match self {
            Came::Ok => "ok",
            Came::Quota => "quota",
            Came::Refused => "refused",
            Came::Error => "error",
            Came::NoReply => "no_reply",
            Came::Rejected => "rejected",
            Came::Unanswered => "unanswered",
        }
    }

    fn named(name: &str) -> Option<Came> {
        Came::ALL.into_iter().find(|came| came.name() == name)
    }

    /// Of an attempt that got a reply, as the pool judges that.
    pub(crate) fn of(outcome: &Outcome) -> Came {
        match outcome {
            Outcome::Ok => Came::Ok,
            Outcome::Quota { .. } => Came::Quota,
            Outcome::AuthRejected => Came::Refused,
            Outcome::Transient => Came::Error,
            Outcome::Other => Came::Rejected,
        }
    }
}

/// The attempts of one account that ended in the same way, and with about the
/// same time to the start of the reply.
#[derive(Clone, PartialEq, Debug)]
pub struct Counted {
    pub account_id: i64,
    pub came: Came,
    /// Of good replies only: how fast an error comes says nothing.
    pub took: Option<Duration>,
    pub count: u64,
}

/// The account, what came, and the step of the time it took.
type Of = (i64, Came, Step);

pub struct Attempts {
    counts: Hourly<Of>,
    started: SystemTime,
    /// By provider and account, since then.
    since_start: Mutex<BTreeMap<(String, i64), Ended>>,
}

impl Default for Attempts {
    fn default() -> Attempts {
        Attempts {
            counts: Hourly::default(),
            started: SystemTime::now(),
            since_start: Mutex::default(),
        }
    }
}

impl Attempts {
    pub fn note(&self, at: SystemTime, account_id: i64, came: Came, took: Option<Duration>) {
        let step = took.map_or(Step::NONE, Step::of);
        self.counts.note(at, (account_id, came, step));
    }

    /// Counts for `since_start`, which `note` does not.
    pub fn ended(&self, provider: &str, account_id: i64, came: Came, took: Option<Duration>) {
        let mut accounts = self.accounts();
        let of = (provider.to_string(), account_id);
        accounts.entry(of).or_default().add(came, took);
    }

    pub(crate) fn started(&self) -> SystemTime {
        self.started
    }

    pub(crate) fn since_start(&self) -> BTreeMap<(String, i64), Ended> {
        self.accounts().clone()
    }

    fn accounts(&self) -> MutexGuard<'_, BTreeMap<(String, i64), Ended>> {
        // Nothing that holds it can leave a count half changed.
        self.since_start
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds the counts to those in the database, and lets go there of what is
    /// too old at `now`, as `prune` does.
    pub async fn store(&self, store: &Store, now: SystemTime) -> Result<(), StoreError> {
        self.counts
            .store(oldest(now), |batch| Self::add(store, batch))
            .await
    }

    async fn add(store: &Store, batch: Batch<Of>) -> Result<(), StoreError> {
        let rows = batch
            .counts
            .into_iter()
            .map(|((hour, (account_id, came, step)), count)| AttemptRow {
                hour,
                account_id,
                came: came.name().to_string(),
                step: i64::from(step.0),
                count: i64::try_from(count).unwrap_or(i64::MAX),
            });
        store
            .add_attempts(batch.uid, rows.collect(), batch.oldest)
            .await
    }

    /// Lets go in the database of what is too old at `now`.
    pub async fn prune(&self, store: &Store, now: SystemTime) -> Result<(), StoreError> {
        store
            .add_attempts(String::new(), Vec::new(), oldest(now))
            .await
    }

    /// The counts from the hour that `since` is in up to now.
    pub async fn since(
        &self,
        store: &Store,
        since: SystemTime,
    ) -> Result<Vec<Counted>, StoreError> {
        let from = hour_of(since);
        let (stored, waiting) = self
            .counts
            .read(
                from,
                |batch| Self::add(store, batch),
                |uid| store.hourly_batch_stored(uid),
                store.attempts_since(from),
            )
            .await?;
        let mut sums: BTreeMap<Of, u64> = BTreeMap::new();
        for row in stored {
            // A newer version may know more.
            if let (Some(came), Ok(step)) = (Came::named(&row.came), u8::try_from(row.step)) {
                let of = (row.account_id, came, Step(step));
                *sums.entry(of).or_default() += row.count.unsigned_abs();
            }
        }
        for ((_, of), count) in waiting {
            *sums.entry(of).or_default() += count;
        }
        let counted = sums
            .into_iter()
            .map(|((account_id, came, step), count)| Counted {
                account_id,
                came,
                took: step.time(),
                count,
            });
        Ok(counted.collect())
    }
}

/// What came of the attempts on one account since the start.
#[derive(Clone, Default)]
pub(crate) struct Ended {
    came: [u64; Came::ALL.len()],
    /// Those that took at most `LIMITS`, each in the first that fits, and then
    /// the longer ones.
    steps: [u64; LIMITS.len() + 1],
    took: Duration,
}

/// Milliseconds, each twice the one before.
const LIMITS: [u64; 12] = [
    128, 256, 512, 1024, 2048, 4096, 8192, 16_384, 32_768, 65_536, 131_072, 262_144,
];

impl Ended {
    fn add(&mut self, came: Came, took: Option<Duration>) {
        if let Some(at) = Came::ALL.iter().position(|one| *one == came) {
            self.came[at] += 1;
        }
        if let Some(took) = took {
            let fits = |limit: &u64| took <= Duration::from_millis(*limit);
            let at = LIMITS.iter().position(fits).unwrap_or(LIMITS.len());
            self.steps[at] += 1;
            self.took = self.took.saturating_add(took);
        }
    }

    pub fn came(&self) -> impl Iterator<Item = (Came, u64)> {
        Came::ALL.into_iter().zip(self.came)
    }

    /// The upper limits in seconds, `None` for none, and how many took at most
    /// that and more than the one before.
    pub fn steps(&self) -> impl Iterator<Item = (Option<f64>, u64)> {
        let limits = LIMITS
            .into_iter()
            .map(|millis| Some(millis as f64 / 1000.0));
        limits.chain([None]).zip(self.steps)
    }

    pub fn seconds(&self) -> f64 {
        self.took.as_secs_f64()
    }
}

/// A time as one of few steps, each a fifth longer than the one before, so that
/// the times of any number of requests take little room. 0 is none.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Step(u8);

/// In how many steps a time doubles.
const PER_DOUBLE: f64 = 4.0;

impl Step {
    const NONE: Step = Step(0);

    /// Step `n` is for more than `2^((n-1)/4)` and up to `2^(n/4)` milliseconds.
    fn of(took: Duration) -> Step {
        let millis = took.as_secs_f64() * 1000.0;
        // Out of range only for a time of no length or of many days.
        Step((PER_DOUBLE * millis.log2()).ceil().clamp(1.0, 250.0) as u8)
    }

    /// The middle of the step, which is at most a tenth off.
    fn time(self) -> Option<Duration> {
        (self != Step::NONE).then(|| {
            let millis = ((f64::from(self.0) - 0.5) / PER_DOUBLE).exp2();
            Duration::from_secs_f64(millis / 1000.0)
        })
    }
}

/// An attempt under way. It is counted however it ends, also when it is dropped
/// because the caller has left.
pub(crate) struct Attempt<'a> {
    state: &'a AppState,
    provider: &'a str,
    account_id: i64,
    at: SystemTime,
    started: Instant,
    came: Came,
}

impl<'a> Attempt<'a> {
    pub fn begin(state: &'a AppState, provider: &'a str, account_id: i64) -> Attempt<'a> {
        Attempt {
            state,
            provider,
            account_id,
            at: state.clock.now(),
            started: Instant::now(),
            came: Came::Unanswered,
        }
    }

    pub fn ended(mut self, came: Came) {
        self.came = came;
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let took = (self.came == Came::Ok).then(|| self.started.elapsed());
        let attempts = &self.state.attempts;
        attempts.note(self.at, self.account_id, self.came, took);
        attempts.ended(self.provider, self.account_id, self.came, took);
    }
}

/// Stores the counts again and again, until it is dropped.
pub(crate) async fn keep_storing(state: AppState) {
    let mut pruned = None;
    loop {
        tokio::time::sleep(STORED_EVERY).await;
        let now = state.clock.now();
        // Once an hour, also while there are no requests.
        if pruned != Some(hour_of(now)) && state.attempts.prune(&state.store, now).await.is_ok() {
            pruned = Some(hour_of(now));
        }
        if let Err(error) = state.attempts.store(&state.store, now).await {
            tracing::warn!(%error, "the counts of attempts wait to be stored");
        }
    }
}

#[cfg(test)]
mod tests;
