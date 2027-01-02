//! Lets go of usage rows that are older than the config keeps them.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::Instant;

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
/// After a failure, such as a database that another program has locked.
const AGAIN_IN: Duration = Duration::from_secs(60);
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
    let mut days = false;
    loop {
        let result = if days {
            store.prune_days(before, AT_ONCE).await
        } else {
            store.prune_ledger(before, AT_ONCE).await
        };
        match result {
            Ok(rows) => {
                if !days {
                    gone += rows;
                }
                if rows < u64::from(AT_ONCE) {
                    if days || !wanted() {
                        break;
                    }
                    days = true;
                    continue;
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

/// An hour since 1970, and how long rows are kept in it.
type Turn = (u64, Option<Duration>);

/// Whose turn has been, so that each is done once.
#[derive(Default)]
struct Turns {
    done: Option<Turn>,
    /// The last one that failed, and when.
    failed: Option<(Turn, Instant)>,
}

impl Turns {
    /// Whether `turn` is to be done at `now`. One that failed waits a while, but
    /// a reload that changes the time is a turn of its own.
    fn is_due(&self, turn: Turn, now: Instant) -> bool {
        let waits = |(last, at): (Turn, Instant)| {
            last == turn && now.saturating_duration_since(at) < AGAIN_IN
        };
        self.done != Some(turn) && !self.failed.is_some_and(waits)
    }

    /// Notes a failure, and says whether the log is to be told: once a turn.
    fn failed(&mut self, turn: Turn, now: Instant) -> bool {
        let before = self.failed.replace((turn, now));
        before.is_none_or(|(last, _)| last != turn)
    }
}

/// Prunes at the start, once an hour, and after a reload that changed the time,
/// until it is dropped. What failed is tried again sooner.
pub(crate) async fn keep_pruning(state: AppState, live: Arc<Live>) {
    let mut turns = Turns::default();
    loop {
        let keep = live.current().ledger.keep();
        let now = state.clock.now();
        let hour = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / HOUR_SECS;
        let turn = (hour, keep);
        if turns.is_due(turn, Instant::now()) {
            let mut error = None;
            if let Some(keep) = keep {
                // A reload may come because the number was wrong.
                let wanted = || live.current().ledger.keep() == Some(keep);
                let pruned = prune(&state.store, keep, now, wanted).await;
                if pruned.rows > 0 {
                    tracing::info!(rows = pruned.rows, "old usage was deleted");
                }
                error = pruned.error;
            }
            match error {
                None => turns.done = Some(turn),
                Some(error) => {
                    if turns.failed(turn, Instant::now()) {
                        tracing::warn!(%error, "old usage could not be deleted");
                    }
                }
            }
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(86_400);

    #[test]
    fn a_turn_that_failed_comes_again_after_a_minute_and_is_said_once() {
        let mut turns = Turns::default();
        let (turn, start) = ((7, Some(35 * DAY)), Instant::now());
        assert!(turns.is_due(turn, start));

        assert!(turns.failed(turn, start));

        assert!(!turns.is_due(turn, start + AGAIN_IN / 2));
        assert!(turns.is_due(turn, start + AGAIN_IN));
        assert!(!turns.failed(turn, start + AGAIN_IN));
        // The next hour is said anew, and does not wait.
        let next = (8, turn.1);
        assert!(turns.is_due(next, start + AGAIN_IN));
        assert!(turns.failed(next, start + AGAIN_IN));
    }

    #[test]
    fn a_reload_does_not_wait_after_a_failure_and_what_is_done_is_done_once() {
        let (mut turns, start) = (Turns::default(), Instant::now());
        turns.failed((7, Some(35 * DAY)), start);
        let changed = (7, Some(36 * DAY));
        assert!(turns.is_due(changed, start));

        turns.done = Some(changed);

        assert!(!turns.is_due(changed, start + 10 * AGAIN_IN));
    }
}
