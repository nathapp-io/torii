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

/// The counts that are not stored yet.
pub(crate) struct Hourly<K> {
    waiting: Mutex<BTreeMap<Of<K>, u64>>,
    /// Held while the counts are moved to the database or read from both
    /// places, so that none is seen twice or missed.
    turn: tokio::sync::Mutex<()>,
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

    /// Gives the counts to `add`, which stores them, all or none, and in the
    /// order they come in. After a failure they wait for the next time.
    pub async fn store<F>(&self, add: impl FnOnce(Vec<(Of<K>, u64)>) -> F) -> Result<(), StoreError>
    where
        F: Future<Output = Result<(), StoreError>>,
    {
        let _turn = self.turn.lock().await;
        // A copy, so that nothing is lost when this is dropped half way.
        let counts: Vec<_> = self.waiting().clone().into_iter().collect();
        if counts.is_empty() {
            return Ok(());
        }
        add(counts.clone()).await?;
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

    /// What `stored` reads from the database, and the counts from the hour
    /// `from` on that are not among it, as they still wait here. Those that
    /// wait in another instance are in neither.
    pub async fn read<T>(
        &self,
        from: i64,
        stored: impl Future<Output = Result<T, StoreError>>,
    ) -> Result<(T, Vec<(Of<K>, u64)>), StoreError> {
        let _turn = self.turn.lock().await;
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
