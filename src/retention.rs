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

/// Deletes the rows older than `keep` at `now` and returns how many. The newest
/// row of each key stays. After an error the rest waits for the next time.
pub async fn prune(store: &Store, keep: Duration, now: SystemTime) -> Result<u64, StoreError> {
    let before = now.checked_sub(keep).unwrap_or(UNIX_EPOCH);
    let mut gone = 0;
    loop {
        let rows = store.prune_ledger(before, AT_ONCE).await?;
        gone += rows;
        if rows < u64::from(AT_ONCE) {
            return Ok(gone);
        }
        tokio::time::sleep(PAUSE).await;
    }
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
                match prune(&state.store, keep, now).await {
                    Ok(0) => {}
                    Ok(rows) => tracing::info!(rows, "old usage was deleted"),
                    Err(error) => tracing::warn!(%error, "old usage could not be deleted"),
                }
            }
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}
