//! Usage rows on their way to the database. They are taken without waiting and
//! stored by one task, oldest first; a row stays here until its insert has been
//! confirmed, so that limits can count it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::{Notify, watch};

use super::ledger::{Counted, Scope};
use super::{Backend, LedgerRow, StoreError};

/// The most rows that wait; a row taken beyond it is lost.
const QUEUE_ROWS: usize = 10_000;
/// The most rows of one insert.
const BATCH_ROWS: usize = 100;
/// The wait after a temporary failure, doubled after each further one while no
/// flush waits.
const FIRST_RETRY: Duration = Duration::from_millis(100);
const LONGEST_RETRY: Duration = Duration::from_secs(5);
const UID_BYTES: usize = 16;

#[derive(Clone)]
pub(super) struct Queued {
    /// Names the row in the database, so that it is stored once and can be
    /// left out of a total it is added to from here.
    pub(super) uid: String,
    pub(super) row: LedgerRow,
}

/// Where the rows go.
pub(super) trait Sink: Send + Sync + 'static {
    /// Stores the rows, all or none, ignoring a uid that is already stored.
    fn insert_rows(&self, rows: &[Queued]) -> impl Future<Output = Result<(), StoreError>> + Send;
}

impl Sink for Arc<Backend> {
    async fn insert_rows(&self, rows: &[Queued]) -> Result<(), StoreError> {
        match &**self {
            Backend::Sqlite(db) => db.insert_rows(rows).await,
            Backend::Postgres(db) => db.insert_rows(rows).await,
        }
    }
}

/// The handle of the writing task, which ends when this is dropped.
pub(super) struct Queue {
    shared: Arc<Shared>,
    /// Nothing is sent: its drop tells the writer.
    _open: watch::Sender<()>,
}

struct Shared {
    /// Held only for short copies, never across an await.
    waiting: Mutex<Waiting>,
    added: Notify,
    /// How many of the rows taken are done with: stored, or refused.
    done: watch::Sender<u64>,
    /// How many flushes are waiting; while any is, the writer does not back off.
    flushes: AtomicUsize,
    /// Ends the writer's wait for its next attempt.
    hurry: Notify,
}

/// Counts one waiting flush for as long as it lives.
struct Flushing<'a>(&'a Shared);

impl<'a> Flushing<'a> {
    fn new(shared: &'a Shared) -> Flushing<'a> {
        shared.flushes.fetch_add(1, Ordering::SeqCst);
        shared.hurry.notify_one();
        Flushing(shared)
    }
}

impl Drop for Flushing<'_> {
    fn drop(&mut self) {
        self.0.flushes.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Waiting {
    /// The oldest is at the front.
    rows: VecDeque<Queued>,
    /// How many rows were ever put in `rows`.
    taken: u64,
    /// Rows lost to a full queue and not yet logged.
    dropped: u64,
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        // Nothing that holds it can leave the rows half changed.
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unstored(&self) -> u64 {
        let waiting = self.waiting();
        waiting.rows.len() as u64 + waiting.dropped
    }

    /// Lets go of the oldest `count` rows.
    fn remove(&self, count: usize) {
        self.waiting().rows.drain(..count);
        self.done.send_modify(|done| *done += count as u64);
    }

    fn stored(&self, count: usize) {
        self.remove(count);
        let dropped = std::mem::take(&mut self.waiting().dropped);
        if dropped > 0 {
            tracing::error!(dropped, "usage rows were lost while the queue was full");
        }
    }
}

impl Queue {
    /// The queue in front of `backend`; it must be made within a runtime.
    pub(super) fn over(backend: Arc<Backend>) -> Queue {
        Queue::start(backend)
    }

    /// Starts the writing task.
    fn start(sink: impl Sink) -> Queue {
        let shared = Arc::new(Shared {
            waiting: Mutex::default(),
            added: Notify::new(),
            done: watch::Sender::new(0),
            flushes: AtomicUsize::new(0),
            hurry: Notify::new(),
        });
        let (open, closed) = watch::channel(());
        tokio::spawn(write(sink, shared.clone(), closed));
        Queue {
            shared,
            _open: open,
        }
    }

    /// Takes a row to be stored soon. Never waits.
    pub(super) fn push(&self, mut row: LedgerRow) {
        // Pricing is complete. Only the bounded display name belongs here.
        row.usage.model = None;
        let uid = URL_SAFE_NO_PAD.encode(rand::random::<[u8; UID_BYTES]>());
        let first_lost = {
            let mut waiting = self.shared.waiting();
            if waiting.rows.len() < QUEUE_ROWS {
                waiting.rows.push_back(Queued { uid, row });
                waiting.taken += 1;
                false
            } else {
                waiting.dropped += 1;
                waiting.dropped == 1
            }
        };
        if first_lost {
            let rows = QUEUE_ROWS;
            tracing::error!(rows, "the usage queue is full; new rows are lost");
        }
        self.shared.added.notify_one();
    }

    /// The uid and the counts of each row that is not confirmed as stored, all
    /// copied under one lock.
    pub(super) fn waiting_rows(&self) -> Vec<(String, Counted)> {
        let waiting = self.shared.waiting();
        let rows = waiting.rows.iter();
        rows.map(|q| (q.uid.clone(), q.row.counted())).collect()
    }

    /// The keys that have a row that is not confirmed as stored, each once and
    /// in order.
    pub(super) fn waiting_keys(&self) -> Vec<i64> {
        let waiting = self.shared.waiting();
        let mut keys: Vec<i64> = waiting.rows.iter().map(|q| q.row.key_id).collect();
        drop(waiting);
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// The uid and the counts of each row that is not confirmed as stored and
    /// that `keep` takes, which may change the counts it is shown. Only those
    /// are copied, under one lock.
    pub(super) fn waiting_in(
        &self,
        mut keep: impl FnMut(&mut Counted) -> bool,
    ) -> Vec<(String, Counted)> {
        let waiting = self.shared.waiting();
        let rows = waiting.rows.iter().filter_map(|q| {
            let mut counted = q.row.counted();
            keep(&mut counted).then(|| (q.uid.clone(), counted))
        });
        rows.collect()
    }

    /// The uid and the counts of each row in any of these scopes that is not
    /// confirmed as stored, all copied under one lock.
    pub(super) fn waiting_for(&self, scopes: &[Scope]) -> Vec<(String, Counted)> {
        let waiting = self.shared.waiting();
        let asked = |row: &LedgerRow| {
            let holds = |scope: &Scope| scope.holds(row.key_id, row.project_id);
            scopes.iter().any(holds)
        };
        let rows = waiting.rows.iter().filter(|q| asked(&q.row));
        rows.map(|q| (q.uid.clone(), q.row.counted())).collect()
    }

    /// Waits until the rows taken so far are stored; false when `within` ran
    /// out.
    pub(super) async fn flush(&self, within: Duration) -> bool {
        let taken = self.shared.waiting().taken;
        let mut done = self.shared.done.subscribe();
        if *done.borrow() >= taken {
            return true;
        }
        let _flushing = Flushing::new(&self.shared);
        let all_done = done.wait_for(|done| *done >= taken);
        matches!(tokio::time::timeout(within, all_done).await, Ok(Ok(_)))
    }

    /// The rows not in the database: those waiting and those lost unlogged.
    pub(super) fn unstored(&self) -> u64 {
        self.shared.unstored()
    }
}

/// Says what was lost when the writer ends, also when the runtime ends it.
struct Ending(Arc<Shared>);

impl Drop for Ending {
    fn drop(&mut self) {
        let lost = self.0.unstored();
        if lost > 0 {
            tracing::error!(lost, "usage rows were not stored before the store closed");
        }
    }
}

/// Stores the waiting rows until the queue's handle is gone and either nothing
/// is left or the database cannot take it now.
async fn write(sink: impl Sink, shared: Arc<Shared>, mut open: watch::Receiver<()>) {
    let ending = Ending(shared);
    let shared = &ending.0;
    let mut retry = FIRST_RETRY;
    // So that an outage is logged when it starts and when it ends only.
    let mut failing = false;
    loop {
        // Read before the rows, so none taken before the close is missed.
        let closed = open.has_changed().is_err();
        let batch: Vec<Queued> = {
            let waiting = shared.waiting();
            waiting.rows.iter().take(BATCH_ROWS).cloned().collect()
        };
        if batch.is_empty() {
            if closed {
                return;
            }
            tokio::select! {
                () = shared.added.notified() => {}
                _ = open.changed() => {}
            }
            continue;
        }
        match store(&sink, shared, &batch).await {
            Ok(()) => {
                if failing {
                    tracing::info!("storing usage rows works again");
                }
                failing = false;
                retry = FIRST_RETRY;
            }
            Err(error) => {
                if !failing {
                    let waiting = shared.waiting().rows.len();
                    tracing::warn!(%error, waiting, "cannot store usage rows; they are kept");
                }
                failing = true;
                if closed {
                    return;
                }
                let wait = if shared.flushes.load(Ordering::SeqCst) > 0 {
                    FIRST_RETRY
                } else {
                    let wait = retry;
                    retry = (retry * 2).min(LONGEST_RETRY);
                    wait
                };
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = shared.hurry.notified() => {}
                    _ = open.changed() => {}
                }
            }
        }
    }
}

/// Stores the oldest rows, which `batch` copies. An error is temporary: what is
/// still waiting is to be tried again later.
async fn store(sink: &impl Sink, shared: &Shared, batch: &[Queued]) -> Result<(), StoreError> {
    match sink.insert_rows(batch).await {
        Ok(()) => shared.stored(batch.len()),
        Err(error) if error.is_temporary() => return Err(error),
        // One row at a time, to find the one at fault.
        Err(_) => {
            for row in batch {
                match sink.insert_rows(std::slice::from_ref(row)).await {
                    Ok(()) => shared.stored(1),
                    Err(error) if error.is_temporary() => return Err(error),
                    Err(error) => {
                        if matches!(error, StoreError::Panicked) {
                            tracing::error!(
                                "storing a usage row failed unexpectedly; it is dropped"
                            );
                        } else {
                            tracing::error!(%error, "the database refused a usage row; it is dropped");
                        }
                        shared.remove(1);
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
