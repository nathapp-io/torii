//! The order of accounts by how full the provider says their limits are.

use super::*;
use crate::quota::Limit;

const SOURCE: u64 = 7;
const BY_ORDER: Choice = Choice {
    source: SOURCE,
    emptiest: false,
};
const EMPTIEST: Choice = Choice {
    source: SOURCE,
    emptiest: true,
};
const DAY: u64 = 86_400;

impl Fixture {
    /// Notes one limit of the account, a week that is `percent` used and ends
    /// `resets` seconds from now; one that never ends when that is `None`.
    fn note(&self, id: i64, percent: f64, resets: Option<u64>) {
        let now = self.clock.now();
        let limit = Limit {
            name: "week".to_string(),
            percent,
            resets: resets.map(|secs| now + seconds(secs)),
            seen: now,
        };
        self.pool
            .note_quota(self.pool.taken(id), SOURCE, vec![limit]);
    }

    async fn chosen(&self, choice: Choice, bound: Option<i64>) -> Vec<String> {
        let found = self.pool.candidates("prov", choice, bound).await.unwrap();
        found.into_iter().map(|account| account.name).collect()
    }

    async fn three(&self) -> i64 {
        let made = self.store.add_account("prov", "three", b"3").await;
        made.unwrap().id
    }
}

#[tokio::test]
async fn a_full_account_is_tried_last_until_its_limit_resets() {
    let f = fixture().await;
    f.note(f.one, 99.9, Some(DAY));
    assert_eq!(f.chosen(BY_ORDER, None).await, ["one", "two"]);

    f.note(f.one, 100.0, Some(DAY));
    assert_eq!(f.chosen(BY_ORDER, None).await, ["two", "one"]);
    let full = f.pool.full(f.one, SOURCE).unwrap();
    assert_eq!(full.limit, "week");
    assert_eq!(full.resets, Some(f.clock.now() + seconds(DAY)));
    assert_eq!(f.pool.full(f.two, SOURCE), None);

    f.clock.advance(seconds(DAY));
    assert_eq!(f.chosen(BY_ORDER, None).await, ["one", "two"]);
    assert_eq!(f.pool.full(f.one, SOURCE), None);
}

#[tokio::test]
async fn a_newer_number_ends_it_at_once() {
    let f = fixture().await;
    f.note(f.one, 100.0, Some(DAY));
    f.note(f.one, 40.0, Some(DAY));

    assert_eq!(f.chosen(BY_ORDER, None).await, ["one", "two"]);
}

#[tokio::test]
async fn what_another_address_said_is_not_gone_by() {
    let f = fixture().await;
    f.note(f.one, 100.0, Some(DAY));
    let elsewhere = Choice {
        source: SOURCE + 1,
        emptiest: true,
    };

    assert_eq!(f.chosen(elsewhere, None).await, ["one", "two"]);
    assert_eq!(f.pool.full(f.one, SOURCE + 1), None);
}

#[tokio::test]
async fn full_accounts_come_after_resting_ones_the_soonest_reset_first() {
    let f = fixture().await;
    let three = f.three().await;
    let four = f.store.add_account("prov", "four", b"4").await.unwrap().id;
    // One that never resets, one that does in two days, one in a day.
    f.note(f.one, 100.0, None);
    f.note(f.two, 120.0, Some(2 * DAY));
    f.note(three, 100.0, Some(DAY));
    f.pool.report(f.pool.taken(four), &RETRY_NONE).unwrap();

    assert_eq!(
        f.chosen(BY_ORDER, None).await,
        ["four", "three", "two", "one"]
    );
}

#[tokio::test]
async fn an_account_that_is_full_and_resting_counts_as_full() {
    let f = fixture().await;
    let three = f.three().await;
    f.note(f.one, 100.0, Some(DAY));
    f.report(&RETRY_NONE);
    f.pool.report(f.pool.taken(f.two), &RETRY_NONE).unwrap();

    assert_eq!(f.chosen(BY_ORDER, None).await, ["three", "two", "one"]);
    let _ = three;
}

#[tokio::test]
async fn a_conversation_leaves_a_full_account_and_no_other() {
    let f = fixture().await;
    f.note(f.two, 80.0, Some(DAY));
    assert_eq!(f.chosen(BY_ORDER, Some(f.two)).await, ["two", "one"]);
    assert_eq!(f.chosen(EMPTIEST, Some(f.two)).await, ["two", "one"]);

    f.note(f.two, 100.0, Some(DAY));
    assert_eq!(f.chosen(BY_ORDER, Some(f.two)).await, ["one", "two"]);
}

#[tokio::test]
async fn the_emptiest_account_is_first_only_where_that_is_asked_for() {
    let f = fixture().await;
    let three = f.three().await;
    f.note(f.one, 50.0, Some(DAY));
    f.note(f.two, 30.0, Some(DAY));
    f.note(three, 0.0, Some(DAY));

    assert_eq!(f.chosen(BY_ORDER, None).await, ["one", "two", "three"]);
    assert_eq!(f.chosen(EMPTIEST, None).await, ["three", "two", "one"]);
}

#[tokio::test]
async fn the_highest_of_an_accounts_limits_counts() {
    let f = fixture().await;
    let now = f.clock.now();
    let limit = |name: &str, percent, resets: u64| Limit {
        name: name.to_string(),
        percent,
        resets: Some(now + seconds(resets)),
        seen: now,
    };
    let limits = vec![limit("5h", 0.0, 3600), limit("week", 50.0, DAY)];
    f.pool.note_quota(f.pool.taken(f.one), SOURCE, limits);
    f.note(f.two, 30.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["two", "one"]);

    // A limit that has begun anew says nothing any more.
    let limits = vec![limit("5h", 90.0, 3600), limit("week", 10.0, DAY)];
    f.pool.note_quota(f.pool.taken(f.one), SOURCE, limits);
    assert_eq!(f.chosen(EMPTIEST, None).await, ["two", "one"]);
    f.clock.advance(seconds(3600));
    f.note(f.two, 30.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "two"]);
}

#[tokio::test]
async fn the_preferred_account_stays_until_another_is_ten_points_emptier() {
    let f = fixture().await;
    f.note(f.one, 0.0, Some(DAY));
    f.note(f.two, 0.0, Some(DAY));
    // Equal ones in the order set.
    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "two"]);

    f.note(f.one, 9.9, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "two"]);
    f.note(f.one, 10.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["two", "one"]);

    // And back only by as much.
    f.note(f.two, 19.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["two", "one"]);
    f.note(f.two, 20.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "two"]);
}

#[tokio::test]
async fn a_preferred_account_that_rests_or_is_full_gives_way() {
    let f = fixture().await;
    let three = f.three().await;
    f.note(f.one, 0.0, Some(DAY));
    f.note(f.two, 5.0, Some(DAY));
    f.note(three, 3.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "three", "two"]);

    f.report(&RETRY_NONE);
    assert_eq!(f.chosen(EMPTIEST, None).await, ["three", "two", "one"]);
    // The rest is over, and the one that took over stays.
    f.report(&Outcome::Ok);
    assert_eq!(f.chosen(EMPTIEST, None).await, ["three", "one", "two"]);

    f.note(three, 100.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "two", "three"]);
}

#[tokio::test]
async fn an_account_of_which_nothing_is_known_counts_as_empty() {
    let f = fixture().await;
    let three = f.three().await;
    // Nothing known of any: the order set.
    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "two", "three"]);

    f.note(f.one, 50.0, Some(DAY));
    f.note(f.two, 20.0, Some(DAY));
    // So it is tried, which is how the numbers of some providers come.
    assert_eq!(f.chosen(EMPTIEST, None).await, ["three", "two", "one"]);
    f.note(three, 40.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["two", "three", "one"]);
}

#[tokio::test]
async fn of_two_accounts_the_one_that_took_over_stays() {
    let f = fixture().await;
    f.note(f.one, 0.0, Some(DAY));
    f.note(f.two, 5.0, Some(DAY));
    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "two"]);

    f.report(&RETRY_NONE);
    assert_eq!(f.chosen(EMPTIEST, None).await, ["two", "one"]);
    f.report(&Outcome::Ok);

    assert_eq!(f.chosen(EMPTIEST, None).await, ["two", "one"]);
}

#[tokio::test]
async fn a_bound_conversation_keeps_its_account_before_the_emptiest() {
    let f = fixture().await;
    let three = f.three().await;
    f.note(f.one, 50.0, Some(DAY));
    f.note(f.two, 30.0, Some(DAY));
    f.note(three, 0.0, Some(DAY));

    assert_eq!(
        f.chosen(EMPTIEST, Some(f.one)).await,
        ["one", "three", "two"]
    );
}

#[tokio::test]
async fn each_provider_has_a_preferred_account_of_its_own() {
    let f = fixture().await;
    let other = f.store.add_account("other", "a", b"a").await.unwrap().id;
    let second = f.store.add_account("other", "b", b"b").await.unwrap().id;
    for (id, percent) in [(f.one, 0.0), (f.two, 5.0), (other, 5.0), (second, 0.0)] {
        f.note(id, percent, Some(DAY));
    }

    let of_other = f.pool.candidates("other", EMPTIEST, None).await.unwrap();

    assert_eq!(f.chosen(EMPTIEST, None).await, ["one", "two"]);
    assert_eq!(of_other[0].name, "b");
}

#[tokio::test]
async fn an_account_that_the_operator_starts_over_is_full_no_more() {
    let f = fixture().await;
    f.note(f.one, 100.0, Some(DAY));

    f.pool.clear(f.one);

    assert_eq!(f.pool.full(f.one, SOURCE), None);
    assert_eq!(f.chosen(BY_ORDER, None).await, ["one", "two"]);
}
