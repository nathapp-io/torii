//! Lets go of usage rows that are older than the config keeps them.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::AppState;
use crate::live::Live;
use crate::store::{Store, StoreError};

/// How many rows go in one statement. SQLite has one connection, for which
/// requests wait meanwhile: a few milliseconds.
const AT_ONCE: u32 = 1000;
/// Between two of them, so that requests and their rows get their turn.
const PAUSE: Duration = Duration::from_millis(100);
/// How often to look whether it is time, which a reload may have changed.
const LOOK_EVERY: Duration = Duration::from_secs(5);
const HOUR_SECS: u64 = 3600;

pub struct Pruned {
    /// How many rows are gone, also when it ended early.
    pub rows: u64,
    /// Why it did. The rest waits for the next time.
    pub error: Option<StoreError>,
}

/// Deletes the rows older than `keep` at `now`, but for the newest one of each
/// key, for as long as that is `wanted`.
pub async fn prune(
    store: &Store,
    keep: Duration,
    now: SystemTime,
    wanted: impl Fn() -> bool,
) -> Pruned {
    let before = now.checked_sub(keep).unwrap_or(UNIX_EPOCH);
    let mut gone = 0;
    let mut error = None;
    loop {
        match store.prune_ledger(before, AT_ONCE).await {
            Ok(rows) => {
                gone += rows;
                if rows < u64::from(AT_ONCE) {
                    break;
                }
            }
            Err(why) => {
                error = Some(why);
                break;
            }
        }
        tokio::time::sleep(PAUSE).await;
        if !wanted() {
            break;
        }
    }
    Pruned { rows: gone, error }
}

/// Prunes at the start, once an hour, and after a reload that changed the time,
/// until it is dropped.
pub(crate) async fn keep_pruning(state: AppState, live: Arc<Live>) {
    let mut done = None;
    loop {
        let keep = live.current().ledger.keep();
        let now = state.clock.now();
        let hour = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / HOUR_SECS;
        if done != Some((hour, keep)) {
            // Also after a failure, so that it is said once an hour.
            done = Some((hour, keep));
            if let Some(keep) = keep {
                // A reload may come because the number was wrong.
                let wanted = || live.current().ledger.keep() == Some(keep);
                let Pruned { rows, error } = prune(&state.store, keep, now, wanted).await;
                if rows > 0 {
                    tracing::info!(rows, "old usage was deleted");
                }
                if let Some(error) = error {
                    tracing::warn!(%error, "old usage could not be deleted");
                }
            }
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}
