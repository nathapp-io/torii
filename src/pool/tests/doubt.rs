//! What torii's own requests with a key say about it.

use super::*;
use crate::pool::doubt::FORGOTTEN_AFTER;

impl Fixture {
    fn taken(&self) -> Taken {
        self.pool.taken(self.one)
    }

    fn refused(&self, unauthorized: bool) -> Option<Doubt> {
        self.pool.key_refused(self.taken(), unauthorized, 1)
    }
}

#[tokio::test]
async fn a_key_is_checked_once_in_five_minutes_also_after_a_success() {
    let f = fixture().await;
    assert!(f.pool.due_for_check(f.taken()));
    assert!(!f.pool.due_for_check(f.taken()));

    f.report(&Outcome::Ok);
    assert!(!f.pool.due_for_check(f.taken()));
    f.clock.advance(seconds(299));
    assert!(!f.pool.due_for_check(f.taken()));
    f.clock.advance(seconds(1));

    assert!(f.pool.due_for_check(f.taken()));
}

#[tokio::test]
async fn a_cleared_account_is_due_at_once() {
    let f = fixture().await;
    let before = f.taken();
    assert!(f.pool.due_for_check(before));

    f.pool.clear(f.one);

    assert!(!f.pool.due_for_check(before));
    assert!(f.pool.due_for_check(f.taken()));
}

#[tokio::test]
async fn refused_checks_add_up_from_the_first() {
    let f = fixture().await;
    f.refused(true);
    f.clock.advance(seconds(300));
    f.refused(false);
    f.clock.advance(seconds(300));

    let expected = Doubt {
        since: start(),
        refused: 3,
        // In a row: the 403 between them ends the first one's.
        unauthorized: 1,
    };
    assert_eq!(f.refused(true), Some(expected));
}

#[tokio::test]
async fn a_good_answer_to_a_caller_clears_the_doubt() {
    let f = fixture().await;
    f.refused(true);
    f.refused(true);
    f.report(&Outcome::Ok);
    assert_eq!(f.refused(true).unwrap().refused, 1);

    // Also one that is too old to end the rest.
    let before = f.taken();
    f.report(&RETRY_NONE);
    f.pool.report(before, &Outcome::Ok).unwrap();

    assert_eq!(f.cooling(), Some(seconds(300)));
    assert_eq!(f.refused(true).unwrap().refused, 1);
}

#[tokio::test]
async fn a_check_that_works_ends_only_a_rest_for_a_refusal() {
    let f = fixture().await;
    f.refused(true);
    f.pool.confirm_rejected(&[f.taken()]);
    f.pool.key_works(f.taken());
    assert_eq!(f.cooling(), None);
    assert_eq!(f.refused(true).unwrap().refused, 1);
    f.pool.confirm_rejected(&[f.taken()]);
    assert_eq!(f.cooling(), Some(seconds(300)));
    f.pool.clear(f.one);

    for outcome in [RETRY_NONE, Outcome::Transient] {
        f.report(&outcome);
        let rest = (f.cooling(), f.reason());
        f.refused(true);
        f.pool.key_works(f.taken());

        assert_eq!((f.cooling(), f.reason()), rest);
        assert!(f.pool.failures(f.one).is_some());
        assert_eq!(f.refused(true).unwrap().refused, 1);
        f.pool.clear(f.one);
    }
}

#[tokio::test]
async fn a_refused_key_rests_with_the_backoff() {
    let f = fixture().await;
    f.pool.rest_refused(f.taken());
    assert_eq!(f.cooling(), Some(seconds(300)));
    assert_eq!(f.reason(), Some(CoolingReason::KeyRefused));
    f.clock.advance(seconds(300));
    f.pool.rest_refused(f.taken());
    assert_eq!(f.cooling(), Some(seconds(600)));

    f.pool.key_works(f.taken());

    assert_eq!(f.cooling(), None);
}

#[tokio::test]
async fn a_check_of_a_cleared_account_says_nothing() {
    let f = fixture().await;
    let before = f.taken();
    f.pool.clear(f.one);

    assert_eq!(f.pool.key_refused(before, true, 1), None);
    f.pool.rest_refused(before);
    assert_eq!(f.cooling(), None);
    assert!(f.pool.failures(f.one).is_none());
    f.pool.confirm_rejected(&[f.taken()]);
    f.pool.key_works(before);

    assert_eq!(f.cooling(), Some(seconds(300)));
}

#[tokio::test]
async fn an_answer_is_remembered_until_the_account_is_cleared() {
    let f = fixture().await;
    let answered = |since| f.pool.answered_since(f.one, since);
    assert!(!answered(start()));
    f.report(&Outcome::Ok);
    assert!(answered(start()));
    assert!(!answered(start() + seconds(1)));
    f.report(&RETRY_NONE);
    assert!(answered(start()));

    f.pool.clear(f.one);

    assert!(!answered(start()));
}

#[tokio::test]
async fn each_refused_check_counts_as_a_failure() {
    let f = fixture().await;
    for _ in 0..3 {
        f.refused(false);
    }

    assert_eq!(f.pool.failures(f.one).unwrap().count, 3);
    assert!(!f.pool.is_proven(f.one));
}

#[tokio::test]
async fn refused_checks_far_apart_or_at_another_place_do_not_add_up() {
    let f = fixture().await;
    f.refused(true);
    f.clock.advance(FORGOTTEN_AFTER);
    assert_eq!(f.refused(true).unwrap().refused, 2);
    f.clock.advance(FORGOTTEN_AFTER + seconds(1));
    let anew = Doubt {
        since: f.clock.now(),
        refused: 1,
        unauthorized: 1,
    };
    assert_eq!(f.refused(true), Some(anew));

    f.refused(true);

    assert_eq!(f.pool.key_refused(f.taken(), true, 2), Some(anew));
}

#[tokio::test]
async fn a_disabled_account_has_no_doubt_left() {
    let f = fixture().await;
    f.refused(true);
    let set = |enabled| f.store.set_account_enabled(f.one, enabled, None);
    set(false).await.unwrap();
    f.names().await;
    set(true).await.unwrap();

    assert_eq!(f.refused(true).unwrap().refused, 1);
}
