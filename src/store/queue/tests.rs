use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use tokio::time::Instant;
use tracing::subscriber::DefaultGuard;

use super::*;
use crate::store::{Scope, new_request_id};
use crate::usage::Usage;
use crate::wire::Wire;

/// A database that does what the test tells it to.
#[derive(Default)]
struct Scripted {
    /// How many inserts fail as busy before one works.
    busy: AtomicUsize,
    /// Every insert fails as busy while this is set.
    down: AtomicBool,
    /// How many inserts were asked for.
    calls: AtomicUsize,
    /// The key whose row, inserted alone, fails as busy the first time.
    busy_alone: Option<i64>,
    failed_alone: AtomicBool,
    /// The key whose row is never accepted.
    refused_key: Option<i64>,
    /// The key whose row makes the insert panic.
    panicking_key: Option<i64>,
    /// No insert ever ends.
    hangs: bool,
    stored: Mutex<Vec<String>>,
}

impl Scripted {
    fn busy(times: usize) -> Arc<Scripted> {
        Arc::new(Scripted {
            busy: AtomicUsize::new(times),
            ..Scripted::default()
        })
    }

    fn stored(&self) -> Vec<String> {
        self.stored.lock().unwrap().clone()
    }
}

impl Sink for Arc<Scripted> {
    async fn insert_rows(&self, rows: &[Queued]) -> Result<(), StoreError> {
        if self.hangs {
            std::future::pending::<()>().await;
        }
        let less = |left: usize| left.checked_sub(1);
        let order = Ordering::SeqCst;
        self.calls.fetch_add(1, order);
        let alone = rows.len() == 1 && Some(rows[0].row.key_id) == self.busy_alone;
        if self.down.load(order) || (alone && !self.failed_alone.swap(true, order)) {
            return Err(failure(rusqlite::ffi::SQLITE_BUSY));
        }
        if self.busy.try_update(order, order, less).is_ok() {
            return Err(failure(rusqlite::ffi::SQLITE_BUSY));
        }
        if rows
            .iter()
            .any(|q| Some(q.row.key_id) == self.panicking_key)
        {
            return Err(StoreError::Panicked);
        }
        let refused = rows.iter().any(|q| Some(q.row.key_id) == self.refused_key);
        if refused {
            return Err(failure(rusqlite::ffi::SQLITE_CONSTRAINT));
        }
        let uids = rows.iter().map(|q| q.uid.clone());
        self.stored.lock().unwrap().extend(uids);
        Ok(())
    }
}

fn failure(code: i32) -> StoreError {
    let error = rusqlite::ffi::Error::new(code);
    StoreError::Sqlite(rusqlite::Error::SqliteFailure(error, None))
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Lines {
    fn all(&self) -> Vec<String> {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        text.lines().map(str::to_string).collect()
    }
}

/// A queue over `sink` and what it logs. Every test captures, so that no
/// thread decides for another that a log line is never wanted.
fn queue(sink: &Arc<Scripted>) -> (Queue, Lines, DefaultGuard) {
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (Queue::start(sink.clone()), lines, guard)
}

fn row(key_id: i64) -> LedgerRow {
    LedgerRow {
        at: UNIX_EPOCH,
        key_id,
        project_id: 0,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::Opaque,
        model: None,
        status: 200,
        latency_ms: 1,
        completed: true,
        usage: Usage::default(),
        cost_usd: None,
        billable: false,
        provider_request_id: None,
    }
}

fn uids(queue: &Queue, key_id: i64) -> Vec<String> {
    let waiting = queue.waiting_for(&[Scope::Key(key_id)]);
    waiting.into_iter().map(|(uid, _)| uid).collect()
}

/// Lets the writer run for this long.
async fn pass(millis: u64) {
    tokio::time::sleep(Duration::from_millis(millis)).await;
}

#[tokio::test(start_paused = true)]
async fn a_temporary_failure_is_retried_until_it_works() {
    // The waits double from 100 ms and stop growing at 5 s.
    for (failures, millis) in [(5, 3_100), (8, 16_300)] {
        let sink = Scripted::busy(failures);
        let (queue, _, _guard) = queue(&sink);
        // More than one batch.
        (0..150).for_each(|_| queue.push(new_request_id(), row(1)));
        let taken = uids(&queue, 1);

        pass(millis - 50).await;
        assert!(sink.stored().is_empty());
        pass(100).await;

        assert_eq!(sink.stored(), taken);
        assert!(uids(&queue, 1).is_empty());
        let distinct: std::collections::HashSet<_> = taken.iter().collect();
        assert_eq!(distinct.len(), 150);
    }
}

/// A sink that is busy until told otherwise, and a queue that has backed off to
/// its longest wait against it.
async fn backed_off() -> (Arc<Scripted>, Queue, Lines, DefaultGuard) {
    let sink = Arc::new(Scripted {
        down: AtomicBool::new(true),
        ..Scripted::default()
    });
    let (queue, lines, guard) = queue(&sink);
    queue.push(new_request_id(), row(1));
    // Past the attempt at 6.3 s; the next is due at 11.3 s.
    pass(6_400).await;
    (sink, queue, lines, guard)
}

#[tokio::test(start_paused = true)]
async fn a_flush_does_not_wait_out_a_retry_wait() {
    let (sink, queue, _, _guard) = backed_off().await;
    sink.down.store(false, Ordering::SeqCst);
    let started = Instant::now();

    assert!(queue.flush(Duration::from_secs(5)).await);

    assert!(started.elapsed() < Duration::from_millis(50));
    assert_eq!(sink.stored().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_database_that_recovers_during_a_flush_gets_the_rows() {
    let (sink, queue, _, _guard) = backed_off().await;
    let started = Instant::now();
    let recovery = async {
        pass(1_000).await;
        sink.down.store(false, Ordering::SeqCst);
    };

    let (flushed, ()) = tokio::join!(queue.flush(Duration::from_secs(5)), recovery);

    assert!(flushed);
    let waited = started.elapsed().as_millis();
    assert!((1_000..1_200).contains(&waited), "{waited}");
}

#[tokio::test(start_paused = true)]
async fn the_backoff_returns_once_no_flush_waits() {
    let (sink, queue, _, _guard) = backed_off().await;
    assert!(!queue.flush(Duration::from_secs(1)).await);
    let before = sink.calls.load(Ordering::SeqCst);

    pass(20_000).await;

    let after = sink.calls.load(Ordering::SeqCst);
    assert!((1..=6).contains(&(after - before)), "{before} {after}");
}

#[tokio::test(start_paused = true)]
async fn a_failing_database_is_logged_once_and_its_recovery_once() {
    let (sink, queue, lines, _guard) = backed_off().await;
    queue.push(new_request_id(), row(1));
    pass(20_000).await;

    let failing = lines.all();
    assert_eq!(failing.len(), 1, "{failing:?}");
    assert!(failing[0].contains("WARN"), "{failing:?}");
    assert!(failing[0].contains("waiting=1"), "{failing:?}");
    assert!(failing[0].contains("error="), "{failing:?}");

    sink.down.store(false, Ordering::SeqCst);
    pass(5_100).await;
    queue.push(new_request_id(), row(1));
    pass(100).await;

    let lines = lines.all();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].contains("works again"), "{lines:?}");
    assert_eq!(sink.stored().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_temporary_failure_while_finding_a_refused_row_keeps_the_rest() {
    let sink = Arc::new(Scripted {
        refused_key: Some(2),
        busy_alone: Some(3),
        ..Scripted::default()
    });
    let (queue, lines, _guard) = queue(&sink);
    for key in [1, 2, 3, 4] {
        queue.push(new_request_id(), row(key));
    }
    let expected = [uids(&queue, 1), uids(&queue, 3), uids(&queue, 4)].concat();

    assert!(queue.flush(Duration::from_secs(5)).await);

    assert_eq!(sink.stored(), expected);
    let lines = lines.all();
    let refused = lines.iter().filter(|line| line.contains("refused")).count();
    assert_eq!(refused, 1, "{lines:?}");
}

#[tokio::test(start_paused = true)]
async fn a_row_the_database_refuses_is_dropped_and_the_rest_stored() {
    let sink = Arc::new(Scripted {
        refused_key: Some(2),
        ..Scripted::default()
    });
    let (queue, lines, _guard) = queue(&sink);
    for key in [1, 2, 3] {
        queue.push(new_request_id(), row(key));
    }
    let expected = [uids(&queue, 1), uids(&queue, 3)].concat();

    assert!(queue.flush(Duration::from_secs(1)).await);

    assert_eq!(sink.stored(), expected);
    assert_eq!(queue.unstored(), 0);
    let lines = lines.all();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("refused"), "{lines:?}");
    assert!(!lines[0].contains("prov"), "{lines:?}");
}

#[tokio::test(start_paused = true)]
async fn a_row_whose_insert_panics_is_dropped_in_words_of_its_own() {
    let sink = Arc::new(Scripted {
        panicking_key: Some(2),
        ..Scripted::default()
    });
    let (queue, lines, _guard) = queue(&sink);
    for key in [1, 2, 3] {
        queue.push(new_request_id(), row(key));
    }
    let expected = [uids(&queue, 1), uids(&queue, 3)].concat();

    assert!(queue.flush(Duration::from_secs(1)).await);

    assert_eq!(sink.stored(), expected);
    let lines = lines.all();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("storing a usage row failed unexpectedly; it is dropped"),
        "{lines:?}"
    );
    assert!(!lines[0].contains("refused"), "{lines:?}");
}

#[tokio::test(start_paused = true)]
async fn a_full_queue_keeps_the_oldest_rows() {
    let sink = Scripted::busy(usize::MAX);
    let (queue, _, _guard) = queue(&sink);
    queue.push(new_request_id(), row(1));
    let first = uids(&queue, 1).remove(0);

    (1..10_003).for_each(|_| queue.push(new_request_id(), row(1)));
    assert!(!queue.flush(Duration::from_secs(1)).await);

    let waiting = uids(&queue, 1);
    assert_eq!(waiting.len(), 10_000);
    assert_eq!(waiting[0], first);
    assert_eq!(queue.unstored(), 10_003);
}

#[tokio::test(start_paused = true)]
async fn a_full_queue_logs_once_and_then_the_number_lost() {
    let sink = Scripted::busy(0);
    let (queue, lines, _guard) = queue(&sink);

    (0..10_003).for_each(|_| queue.push(new_request_id(), row(1)));

    assert_eq!(lines.all().len(), 1, "{:?}", lines.all());
    assert!(lines.all()[0].contains("full"));
    assert!(queue.flush(Duration::from_secs(5)).await);
    let lines = lines.all();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].contains("dropped=3"), "{lines:?}");
    assert_eq!(sink.stored().len(), 10_000);
    assert_eq!(queue.unstored(), 0);
}

#[tokio::test(start_paused = true)]
async fn flush_gives_up_after_its_deadline() {
    let sink = Arc::new(Scripted {
        hangs: true,
        ..Scripted::default()
    });
    let (queue, _, _guard) = queue(&sink);
    queue.push(new_request_id(), row(1));
    let started = Instant::now();

    assert!(!queue.flush(Duration::from_secs(1)).await);

    assert_eq!(started.elapsed().as_secs(), 1);
    assert_eq!(queue.unstored(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_writer_ends_with_the_queue_even_while_the_database_is_busy() {
    let sink = Scripted::busy(usize::MAX);
    let (queue, _, _guard) = queue(&sink);
    queue.push(new_request_id(), row(1));
    assert!(!queue.flush(Duration::from_secs(1)).await);

    drop(queue);
    tokio::time::sleep(Duration::from_millis(1)).await;

    // The writer held the only other reference.
    assert_eq!(Arc::strong_count(&sink), 1);
}

#[tokio::test(start_paused = true)]
async fn a_writer_that_ends_with_rows_left_logs_how_many_were_lost() {
    let sink = Scripted::busy(usize::MAX);
    let (queue, lines, _guard) = queue(&sink);
    // 10,000 wait and 3 are lost to the full queue.
    (0..10_003).for_each(|_| queue.push(new_request_id(), row(1)));
    assert!(!queue.flush(Duration::from_secs(1)).await);

    drop(queue);
    pass(1).await;

    let lines = lines.all();
    let last = lines.last().unwrap();
    assert!(last.contains("lost=10003"), "{lines:?}");
}

#[tokio::test]
async fn regression_only_the_display_model_waits_in_memory() {
    let queue = Queue::start(Scripted::busy(0));
    let mut item = row(1);
    item.model = Some("short".into());
    item.usage.model = Some("long".repeat(65536));
    queue.push(new_request_id(), item);
    let waiting = queue.shared.waiting();
    let row = &waiting.rows[0].row;
    assert_eq!(row.model.as_deref(), Some("short"));
    assert!(row.usage.model.is_none());
}

/// A check of a project's limit asks for a few rows of a queue that may be long.
#[tokio::test]
async fn only_the_rows_that_are_asked_for_are_copied() {
    let sink = Arc::new(Scripted {
        hangs: true,
        ..Scripted::default()
    });
    let (queue, _lines, _guard) = queue(&sink);
    for key_id in [2, 1, 2] {
        queue.push(new_request_id(), row(key_id));
    }

    assert_eq!(queue.waiting_keys(), [1, 2]);
    let of_one = queue.waiting_in(|row| row.key_id == 1);

    assert_eq!(of_one.len(), 1);
    assert_eq!(of_one[0].0, uids(&queue, 1)[0]);
}
