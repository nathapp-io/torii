use std::cell::RefCell;

use super::*;

type Counts = Vec<(Of<u8>, u64)>;

fn at() -> SystemTime {
    UNIX_EPOCH + 5 * HOUR
}

fn hour() -> i64 {
    hour_of(at())
}

/// Two counts of key 1 whose batch was sent and not confirmed.
async fn with_a_batch_in_doubt() -> Hourly<u8> {
    let counts = Hourly::default();
    counts.note(at(), 1);
    counts.note(at(), 1);
    let stored = counts.store(0, |_| async { Err(StoreError::Cancelled) });
    assert!(matches!(stored.await, Err(StoreError::Cancelled)));
    counts
}

async fn read(counts: &Hourly<u8>, known: Result<bool, StoreError>) -> Result<Counts, StoreError> {
    let unwritable = |_| async { Err(StoreError::Cancelled) };
    let read = counts.read(0, unwritable, |_| async { known }, async { Ok(()) });
    read.await.map(|((), waiting)| waiting)
}

#[tokio::test]
async fn counts_are_read_while_their_batch_cannot_be_written() {
    let counts = with_a_batch_in_doubt().await;

    let waiting = read(&counts, Ok(false)).await.unwrap();

    assert_eq!(waiting, [((hour(), 1), 2)]);
}

#[tokio::test]
async fn a_batch_that_was_written_after_all_is_not_read_twice() {
    let counts = with_a_batch_in_doubt().await;
    counts.note(at(), 1);
    counts.note(at(), 2);

    let waiting = read(&counts, Ok(true)).await.unwrap();

    // What came since is in no batch yet.
    assert_eq!(waiting, [((hour(), 1), 1), ((hour(), 2), 1)]);
}

#[tokio::test]
async fn a_batch_in_doubt_is_sent_again_as_it_was() {
    let counts = with_a_batch_in_doubt().await;
    counts.note(at(), 1);
    read(&counts, Ok(true)).await.unwrap();
    let sent = RefCell::new(Vec::new());

    let stored = counts.store(0, |batch| {
        sent.borrow_mut().push(batch.counts);
        async { Ok(()) }
    });

    stored.await.unwrap();
    let sent = sent.into_inner();
    assert_eq!(sent, [[((hour(), 1), 2)], [((hour(), 1), 1)]]);
    assert_eq!(read(&counts, Ok(false)).await.unwrap(), []);
}

#[tokio::test]
async fn a_read_fails_when_it_cannot_tell_whether_the_batch_was_written() {
    let counts = with_a_batch_in_doubt().await;

    let read = read(&counts, Err(StoreError::Cancelled)).await;

    assert!(matches!(read, Err(StoreError::Cancelled)));
}

/// It would be sent every minute for ever, and hold up all later counts.
#[tokio::test]
async fn a_batch_that_the_database_refuses_for_good_is_let_go() {
    let counts = Hourly::default();
    counts.note(at(), 1);
    let refused = counts.store(0, |_| async { Err(StoreError::Panicked) });
    refused.await.unwrap();
    counts.note(at(), 2);
    let sent = RefCell::new(Vec::new());

    let stored = counts.store(0, |batch| {
        sent.borrow_mut().push(batch.counts);
        async { Ok(()) }
    });

    stored.await.unwrap();
    assert_eq!(sent.into_inner(), [[((hour(), 2), 1)]]);
}
