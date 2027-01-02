//! Counts by hour that are kept in memory and moved to the database now and
//! then, so that counting costs a request nothing.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::store::StoreError;

const HOUR: Duration = Duration::from_secs(3600);
/// How long counts are kept.
pub(crate) const KEPT: Duration = Duration::from_secs(90 * 86_400);
/// How often they are stored. A crash loses what came since.
pub(crate) const STORED_EVERY: Duration = Duration::from_secs(60);

/// The start of an hour in milliseconds since 1970, and what is counted in it.
pub(crate) type Of<K> = (i64, K);

const BATCH_SIZE: usize = 256;

/// A retry must use the exact same counts, even if more requests have arrived.
#[derive(Clone)]
pub(crate) struct Batch<K> {
    pub uid: String,
    pub counts: Vec<(Of<K>, u64)>,
    pub oldest: i64,
}

/// The counts that are not stored yet.
pub(crate) struct Hourly<K> {
    waiting: Mutex<BTreeMap<Of<K>, u64>>,
    /// Held while the counts are moved to the database or read from both
    /// places, so that none is seen twice or missed.
    turn: tokio::sync::Mutex<Option<Batch<K>>>,
}

impl<K> Default for Hourly<K> {
    fn default() -> Self {
        Hourly {
            waiting: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        }
    }
}

impl<K: Ord + Clone> Hourly<K> {
    pub fn note(&self, at: SystemTime, what: K) {
        *self.waiting().entry((hour_of(at), what)).or_default() += 1;
    }

    /// Flush a finite snapshot, retiring each confirmed chunk independently.
    pub async fn store<F>(&self, oldest: i64, add: impl Fn(Batch<K>) -> F) -> Result<(), StoreError>
    where
        F: Future<Output = Result<(), StoreError>>,
    {
        let mut pending = self.turn.lock().await;
        if let Some(batch) = pending.as_mut() {
            batch.oldest = oldest;
        }
        self.confirm(&mut pending, &add).await?;
        let mut snapshot = self.waiting().clone().into_iter();
        loop {
            let counts: Vec<_> = snapshot.by_ref().take(BATCH_SIZE).collect();
            if counts.is_empty() {
                return Ok(());
            }
            *pending = Some(Batch {
                uid: format!("{:032x}", rand::random::<u128>()),
                counts,
                oldest,
            });
            self.confirm(&mut pending, &add).await?;
        }
    }

    /// Keep the batch in the mutex across the await. Cancellation and a lost
    /// commit acknowledgement both leave it available to the next caller.
    async fn confirm<F>(
        &self,
        pending: &mut Option<Batch<K>>,
        add: impl FnOnce(Batch<K>) -> F,
    ) -> Result<(), StoreError>
    where
        F: Future<Output = Result<(), StoreError>>,
    {
        if let Some(batch) = pending.as_ref() {
            add(batch.clone()).await?;
            let mut waiting = self.waiting();
            for (of, stored) in &batch.counts {
                if let Some(count) = waiting.get_mut(of) {
                    *count -= stored;
                    if *count == 0 {
                        waiting.remove(of);
                    }
                }
            }
            *pending = None;
        }
        Ok(())
    }

    /// What `stored` reads from the database, and the counts from the hour
    /// `from` on that are not among it, as they still wait here. Those that
    /// wait in another instance are in neither.
    pub async fn read<T, F>(
        &self,
        from: i64,
        add: impl FnOnce(Batch<K>) -> F,
        stored: impl Future<Output = Result<T, StoreError>>,
    ) -> Result<(T, Vec<(Of<K>, u64)>), StoreError>
    where
        F: Future<Output = Result<(), StoreError>>,
    {
        let mut pending = self.turn.lock().await;
        // A previous write might already be visible to the SELECT.
        self.confirm(&mut pending, add).await?;
        let stored = stored.await?;
        let mut waiting: Vec<_> = self.waiting().clone().into_iter().collect();
        waiting.retain(|((hour, _), _)| *hour >= from);
        Ok((stored, waiting))
    }

    fn waiting(&self) -> MutexGuard<'_, BTreeMap<Of<K>, u64>> {
        // Nothing that holds it can leave a count half changed.
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The first hour that is still kept at `now`.
pub(crate) fn oldest(now: SystemTime) -> i64 {
    hour_of(now.checked_sub(KEPT).unwrap_or(UNIX_EPOCH))
}

pub(crate) fn hour_of(at: SystemTime) -> i64 {
    let hour = HOUR.as_millis();
    let millis = at
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis / hour * hour).unwrap_or(i64::MAX)
}
