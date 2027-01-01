//! How long a quota reply rests an account, and what ends that.

use super::*;

#[tokio::test]
async fn a_success_that_began_before_the_quota_reply_does_not_end_the_rest() {
    let f = fixture().await;
    let before = f.pool.taken(f.one);
    f.report(&retry(Some(seconds(600))));
    f.pool.report(before, &Outcome::Ok).unwrap();
    assert_eq!(f.cooling(), Some(seconds(600)));
    f.report(&Outcome::Ok); // taken during the rest
    assert_eq!(f.cooling(), None);
}

#[tokio::test]
async fn a_longer_retry_after_extends_the_rest_and_not_the_backoff() {
    let f = fixture().await;
    f.report(&RETRY_NONE);
    f.report(&retry(Some(seconds(1000))));
    f.report(&retry(Some(seconds(7)))); // never shortens
    f.report(&RETRY_NONE); // names no time, so changes nothing
    assert_eq!(f.cooling(), Some(seconds(1000)));
    f.clock.advance(seconds(1000));
    f.report(&RETRY_NONE);
    assert_eq!(f.cooling(), Some(seconds(600)));
}

#[tokio::test]
async fn a_quota_reply_during_an_error_rest_starts_a_quota_rest() {
    let f = fixture().await;
    f.report(&Outcome::Transient);
    f.report(&RETRY_NONE);
    assert_eq!(f.cooling(), Some(seconds(300)));
    assert_eq!(f.reason(), Some(CoolingReason::Quota));
}

#[tokio::test]
async fn an_old_success_still_ends_an_error_rest() {
    let f = fixture().await;
    let before = f.pool.taken(f.one);
    f.report(&Outcome::Transient);
    f.pool.report(before, &Outcome::Ok).unwrap();
    assert_eq!(f.cooling(), None);
}

#[tokio::test]
async fn a_quota_reply_during_a_rest_for_a_refusal_is_kept() {
    for (retry_after, rest) in [(None, 600), (Some(seconds(7)), 300)] {
        let f = fixture().await;
        f.pool.confirm_rejected(&[f.pool.taken(f.one)]);

        f.report(&retry(retry_after));
        // The key is good, which says nothing of the quota.
        f.pool.key_works(f.pool.taken(f.one));

        assert_eq!(f.cooling(), Some(seconds(rest)));
        assert_eq!(f.reason(), Some(CoolingReason::Quota));
    }
}
