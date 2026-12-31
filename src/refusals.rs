//! How many requests the gateway refused, by hour, key and reason. Such a
//! request leaves no ledger row, so this is where a tool that hammers a spent
//! limit, or somebody who guesses keys, is seen.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::AppState;
use crate::store::{RefusalRow, Store, StoreError};

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum Reason {
    /// No key that is stored, or none at all.
    UnknownKey,
    /// The key or its project is disabled.
    Disabled,
    Expired,
    /// A provider or a path that the key may not use.
    Forbidden,
    Limit,
    /// Stopped by a request that could not be counted.
    Uncounted,
    /// Too many requests at a time.
    Parallel,
    /// A method, path or header that is never forwarded, or no such provider.
    Invalid,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Refused {
    /// The start of the hour.
    pub hour: SystemTime,
    /// `None` when the key is not known.
    pub key_id: Option<i64>,
    pub reason: Reason,
    pub count: u64,
}

impl Reason {
    const ALL: [Reason; 8] = [
        Reason::UnknownKey,
        Reason::Disabled,
        Reason::Expired,
        Reason::Forbidden,
        Reason::Limit,
        Reason::Uncounted,
        Reason::Parallel,
        Reason::Invalid,
    ];

    /// The name in the database and in the listings.
    pub fn name(self) -> &'static str {
        match self {
            Reason::UnknownKey => "unknown_key",
            Reason::Disabled => "disabled",
            Reason::Expired => "expired",
            Reason::Forbidden => "forbidden",
            Reason::Limit => "limit",
            Reason::Uncounted => "uncounted",
            Reason::Parallel => "parallel",
            Reason::Invalid => "invalid",
        }
    }

    fn named(name: &str) -> Option<Reason> {
        Reason::ALL.into_iter().find(|reason| reason.name() == name)
    }
}

/// The hour in milliseconds since 1970, the key or `NO_KEY`, and the reason.
type Of = (i64, i64, Reason);

/// Ids start at 1.
const NO_KEY: i64 = 0;
const HOUR: Duration = Duration::from_secs(3600);
/// How long counts are kept.
const KEPT: Duration = Duration::from_secs(90 * 86_400);
/// How often they are stored. A crash loses what came since.
const STORED_EVERY: Duration = Duration::from_secs(60);

/// The counts that are not stored yet. There are at most as many as there are
/// keys and reasons for each hour: all keys that are not known count as one.
#[derive(Default)]
pub struct Refusals {
    waiting: Mutex<BTreeMap<Of, u64>>,
    /// Held while the counts are moved to the database or read from both
    /// places, so that none is seen twice or missed.
    turn: tokio::sync::Mutex<()>,
}

impl Refusals {
    /// Counts a request that came `at` and was refused.
    pub fn note(&self, at: SystemTime, key_id: Option<i64>, reason: Reason) {
        let of = (hour_of(at), key_id.unwrap_or(NO_KEY), reason);
        *self.waiting().entry(of).or_default() += 1;
    }

    /// Adds the counts to those in the database, and lets go there of what is
    /// too old at `now`, as `prune` does. After a failure they wait for the
    /// next time.
    pub async fn store(&self, store: &Store, now: SystemTime) -> Result<(), StoreError> {
        let _turn = self.turn.lock().await;
        // A copy, so that nothing is lost when this is dropped half way.
        let counts = self.waiting().clone();
        if counts.is_empty() {
            return Ok(());
        }
        let rows = counts
            .iter()
            .map(|(&(hour, key_id, reason), &count)| RefusalRow {
                hour,
                key_id,
                reason: reason.name().to_string(),
                count: i64::try_from(count).unwrap_or(i64::MAX),
            });
        store.add_refusals(rows.collect(), oldest(now)).await?;
        let mut waiting = self.waiting();
        for (of, stored) in counts {
            if let Some(count) = waiting.get_mut(&of) {
                *count -= stored;
                if *count == 0 {
                    waiting.remove(&of);
                }
            }
        }
        Ok(())
    }

    /// Lets go in the database of what is too old at `now`.
    pub async fn prune(&self, store: &Store, now: SystemTime) -> Result<(), StoreError> {
        store.prune_refusals(oldest(now)).await
    }

    /// The counts of the hour that `since` is in and of all later ones, by
    /// hour, key and reason: those in the database and those that still wait
    /// here, but not those that wait in another instance.
    pub async fn since(
        &self,
        store: &Store,
        since: SystemTime,
    ) -> Result<Vec<Refused>, StoreError> {
        let from = hour_of(since);
        let _turn = self.turn.lock().await;
        let mut counts: BTreeMap<Of, u64> = BTreeMap::new();
        for row in store.refusals_since(from).await? {
            // A newer version may have more reasons.
            if let Some(reason) = Reason::named(&row.reason) {
                counts.insert((row.hour, row.key_id, reason), row.count.unsigned_abs());
            }
        }
        for (&of, &count) in self
            .waiting()
            .iter()
            .filter(|((hour, ..), _)| *hour >= from)
        {
            *counts.entry(of).or_default() += count;
        }
        let refused = counts
            .into_iter()
            .map(|((hour, key_id, reason), count)| Refused {
                hour: UNIX_EPOCH + Duration::from_millis(hour.unsigned_abs()),
                key_id: (key_id != NO_KEY).then_some(key_id),
                reason,
                count,
            });
        Ok(refused.collect())
    }

    fn waiting(&self) -> MutexGuard<'_, BTreeMap<Of, u64>> {
        // Nothing that holds it can leave a count half changed.
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Stores the counts again and again, until it is dropped.
pub(crate) async fn keep_storing(state: AppState) {
    let mut pruned = None;
    loop {
        tokio::time::sleep(STORED_EVERY).await;
        let now = state.clock.now();
        // Once an hour, also while nothing is refused.
        if pruned != Some(hour_of(now)) && state.refusals.prune(&state.store, now).await.is_ok() {
            pruned = Some(hour_of(now));
        }
        if let Err(error) = state.refusals.store(&state.store, now).await {
            tracing::warn!(%error, "the counts of refused requests wait to be stored");
        }
    }
}

/// The first hour that is still kept at `now`.
fn oldest(now: SystemTime) -> i64 {
    hour_of(now.checked_sub(KEPT).unwrap_or(UNIX_EPOCH))
}

fn hour_of(at: SystemTime) -> i64 {
    let hour = HOUR.as_millis();
    let millis = at
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis / hour * hour).unwrap_or(i64::MAX)
}
