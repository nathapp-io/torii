use super::*;

#[test]
fn a_time_is_kept_to_within_a_tenth() {
    for millis in [2, 7, 90, 999, 1000, 1001, 45_000, 3_600_000] {
        let took = Duration::from_millis(millis);
        let kept = Step::of(took).time().unwrap().as_secs_f64();
        let off = (kept / took.as_secs_f64() - 1.0).abs();
        assert!(off < 0.1, "{millis}: {off}");
    }
}

#[test]
fn no_time_and_any_time_have_a_step() {
    assert_eq!(Step::NONE.time(), None);
    for took in [Duration::ZERO, Duration::from_nanos(1), Duration::MAX] {
        assert!(Step::of(took).time().is_some(), "{took:?}");
    }
}

#[test]
fn a_longer_time_never_has_a_lower_step() {
    let steps: Vec<_> = (0..20_000)
        .map(|millis| Step::of(Duration::from_millis(millis)))
        .collect();
    assert!(steps.is_sorted());
}

#[test]
fn every_name_is_read_back() {
    for came in Came::ALL {
        assert_eq!(Came::named(came.name()), Some(came));
    }
}

#[tokio::test]
async fn a_lost_commit_reply_and_more_attempts_do_not_count_the_batch_twice() {
    let db = crate::testdb::TestDb::temporary().await;
    let store = &db.store().await;
    let attempts = &Attempts::default();
    let now = SystemTime::now();
    for id in 1..=513 {
        attempts.note(now, id, Came::Ok, None);
    }
    let result = attempts
        .counts
        .store(oldest(now), |batch| async move {
            let ((_, (first_account, _, _)), _) = batch.counts[0];
            Attempts::add(store, batch).await?;
            if first_account == 257 {
                // Arrivals in confirmed, unconfirmed and unsent chunks.
                for id in [1, 257, 513] {
                    attempts.note(now, id, Came::Ok, None);
                }
                return Err(StoreError::Cancelled);
            }
            Ok(())
        })
        .await;
    assert!(matches!(result, Err(StoreError::Cancelled)));
    assert_eq!(store.attempts_since(0).await.unwrap().len(), 512);

    // Reading has to resolve the missing acknowledgement first.
    let seen = attempts.since(store, now).await.unwrap();
    assert_eq!(seen.len(), 513);
    for row in &seen {
        let extra = matches!(row.account_id, 1 | 257 | 513);
        assert_eq!(row.count, 1 + u64::from(extra));
    }
    attempts.store(store, now).await.unwrap();
    let persisted = Attempts::default().since(store, now).await.unwrap();
    assert_eq!(persisted.len(), seen.len());
    for (after, before) in persisted.iter().zip(seen) {
        assert_eq!(
            (after.account_id, after.count),
            (before.account_id, before.count)
        );
    }

    attempts
        .prune(store, now + crate::hourly::KEPT + Duration::from_secs(3600))
        .await
        .unwrap();
    assert!(db.rows("SELECT uid FROM hourly_batches").await.is_empty());
}

#[tokio::test]
async fn the_store_tells_whether_a_batch_was_written() {
    let db = crate::testdb::TestDb::temporary().await;
    let store = &db.store().await;
    let attempts = Attempts::default();
    let now = SystemTime::now();
    attempts.note(now, 1, Came::Ok, None);
    attempts.store(store, now).await.unwrap();
    let rows = db.rows("SELECT uid FROM hourly_batches").await;
    let uid = rows[0][0].text().unwrap();

    assert!(store.hourly_batch_stored(uid).await.unwrap());
    assert!(!store.hourly_batch_stored("none".to_string()).await.unwrap());
}

/// A receipt is of use until its batch is known to be stored, which takes a
/// minute; the counts themselves are kept for months.
#[tokio::test]
async fn the_receipt_of_a_batch_is_let_go_after_a_week() {
    let db = crate::testdb::TestDb::temporary().await;
    let store = &db.store().await;
    let attempts = Attempts::default();
    let now = SystemTime::now();
    let receipts = || db.rows("SELECT uid FROM hourly_batches");
    attempts.note(now, 1, Came::Ok, None);
    attempts.store(store, now).await.unwrap();
    let first = receipts().await[0][0].text().unwrap();

    let later = now + Duration::from_secs(3600);
    attempts.note(later, 1, Came::Ok, None);
    attempts.store(store, later).await.unwrap();
    assert_eq!(receipts().await.len(), 2);

    let next_day = now + Duration::from_secs(26 * 3600);
    attempts.note(next_day, 1, Came::Ok, None);
    attempts.store(store, next_day).await.unwrap();
    assert_eq!(receipts().await.len(), 3);

    let next_week = now + Duration::from_secs(9 * 86_400);
    attempts.note(next_week, 1, Came::Ok, None);
    attempts.store(store, next_week).await.unwrap();

    let left = receipts().await;
    assert_eq!(left.len(), 1);
    assert_ne!(left[0][0].text().unwrap(), first);
    // The counts stay.
    assert_eq!(attempts.since(store, now).await.unwrap()[0].count, 4);
}
