//! How many requests the gateway refused, by hour, key and reason. Such a
//! request leaves no ledger row, so this is where a tool that hammers a spent
//! limit, or somebody who guesses keys, is seen.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::AppState;
use crate::hourly::{Batch, Hourly, STORED_EVERY, hour_of, oldest};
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
    pub(crate) const ALL: [Reason; 8] = [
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

/// The key or `NO_KEY`, and the reason.
type Of = (i64, Reason);

/// Ids start at 1.
const NO_KEY: i64 = 0;

/// The counts that are not stored yet. There are at most as many as there are
/// keys and reasons for each hour: all keys that are not known count as one.
#[derive(Default)]
pub struct Refusals {
    counts: Hourly<Of>,
    /// Since the start, as `Reason::ALL` lists them.
    since_start: [AtomicU64; Reason::ALL.len()],
}

impl Refusals {
    /// Counts a request that came `at` and was refused.
    pub fn note(&self, at: SystemTime, key_id: Option<i64>, reason: Reason) {
        self.counts.note(at, (key_id.unwrap_or(NO_KEY), reason));
        if let Some(at) = Reason::ALL.iter().position(|one| *one == reason) {
            self.since_start[at].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The counts since the start, as `Reason::ALL` lists the reasons.
    pub(crate) fn since_start(&self) -> [u64; Reason::ALL.len()] {
        self.since_start
            .each_ref()
            .map(|count| count.load(Ordering::Relaxed))
    }

    /// Adds the counts to those in the database, and lets go there of what is
    /// too old at `now`, as `prune` does. After a failure they wait for the
    /// next time.
    pub async fn store(&self, store: &Store, now: SystemTime) -> Result<(), StoreError> {
        self.counts
            .store(oldest(now), |batch| Self::add(store, batch))
            .await
    }

    async fn add(store: &Store, batch: Batch<Of>) -> Result<(), StoreError> {
        let rows = batch
            .counts
            .into_iter()
            .map(|((hour, (key_id, reason)), count)| RefusalRow {
                hour,
                key_id,
                reason: reason.name().to_string(),
                count: i64::try_from(count).unwrap_or(i64::MAX),
            });
        store
            .add_refusals(batch.uid, rows.collect(), batch.oldest)
            .await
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
        let (stored, waiting) = self
            .counts
            .read(
                from,
                |batch| Self::add(store, batch),
                |uid| store.hourly_batch_stored(uid),
                store.refusals_since(from),
            )
            .await?;
        let mut counts: BTreeMap<(i64, Of), u64> = BTreeMap::new();
        for row in stored {
            // A newer version may have more reasons.
            if let Some(reason) = Reason::named(&row.reason) {
                let of = (row.hour, (row.key_id, reason));
                counts.insert(of, row.count.unsigned_abs());
            }
        }
        for (of, count) in waiting {
            *counts.entry(of).or_default() += count;
        }
        let refused = counts
            .into_iter()
            .map(|((hour, (key_id, reason)), count)| Refused {
                hour: UNIX_EPOCH + Duration::from_millis(hour.unsigned_abs()),
                key_id: (key_id != NO_KEY).then_some(key_id),
                reason,
                count,
            });
        Ok(refused.collect())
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
