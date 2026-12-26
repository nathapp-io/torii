use std::time::UNIX_EPOCH;

use axum::http::header::{HeaderName, HeaderValue};

use super::*;
use crate::clock::ManualClock;

const RETRY_NONE: Outcome = Outcome::Quota { retry_after: None };

fn seconds(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn start() -> SystemTime {
    UNIX_EPOCH + seconds(1_800_000_000)
}

struct Fixture {
    pool: Pool,
    store: Store,
    clock: Arc<ManualClock>,
    one: i64,
    two: i64,
}

fn fixture() -> Fixture {
    let store = Store::open_in_memory().unwrap();
    let one = store.add_account("prov", "one", b"1").unwrap().id;
    let two = store.add_account("prov", "two", b"2").unwrap().id;
    let clock = Arc::new(ManualClock::new(start()));
    Fixture {
        pool: Pool::new(store.clone(), clock.clone()),
        store,
        clock,
        one,
        two,
    }
}

impl Fixture {
    fn report(&self, outcome: &Outcome) {
        self.pool.report(self.one, outcome).unwrap();
    }

    /// How long `one` still cools.
    fn cooling(&self) -> Option<Duration> {
        let until = self.pool.cooling_until(self.one)?;
        Some(until.duration_since(self.clock.now()).unwrap())
    }

    fn reason(&self) -> Option<CoolingReason> {
        self.pool.cooling_reason(self.one)
    }

    fn names(&self) -> Vec<String> {
        let candidates = self.pool.candidates("prov", None).unwrap();
        candidates.into_iter().map(|account| account.name).collect()
    }
}

fn classified(status: u16, headers: &[(&'static str, &str)]) -> Outcome {
    let headers: HeaderMap = headers
        .iter()
        .map(|(name, value)| {
            (
                HeaderName::from_static(name),
                HeaderValue::from_str(value).unwrap(),
            )
        })
        .collect();
    classify_at(StatusCode::from_u16(status).ok(), &headers, start())
}

fn retry(after: Option<Duration>) -> Outcome {
    Outcome::Quota { retry_after: after }
}

#[test]
fn classify_table() {
    let by_status = [
        (101, Outcome::Other),
        (200, Outcome::Ok),
        (204, Outcome::Ok),
        (302, Outcome::Ok),
        (400, Outcome::Other),
        (401, Outcome::AuthRejected),
        (402, retry(None)),
        (403, Outcome::Other),
        (404, Outcome::Other),
        (429, retry(None)),
        (500, Outcome::Transient),
        (529, Outcome::Transient),
    ];
    for (status, expected) in by_status {
        assert_eq!(classified(status, &[]), expected, "{status}");
    }
    let none = HeaderMap::new();
    assert_eq!(classify_at(None, &none, start()), Outcome::Transient);
    assert_eq!(classify(None, &none), Outcome::Transient);
}

type RetryCase<'a> = (&'a [(&'static str, &'a str)], Option<Duration>);

#[test]
fn classify_reads_the_retry_headers() {
    let later = httpdate::fmt_http_date(start() + seconds(90));
    let earlier = httpdate::fmt_http_date(start() - seconds(90));
    let far = httpdate::fmt_http_date(start() + seconds(86_400));
    let cases: &[RetryCase] = &[
        (&[("retry-after", "7")], Some(seconds(7))),
        (
            &[("retry-after-ms", "1500")],
            Some(Duration::from_millis(1500)),
        ),
        (
            &[("retry-after-ms", "1500"), ("retry-after", "7")],
            Some(Duration::from_millis(1500)),
        ),
        (
            &[("retry-after-ms", "soon"), ("retry-after", "7")],
            Some(seconds(7)),
        ),
        (&[("retry-after", &later)], Some(seconds(90))),
        (&[("retry-after", &earlier)], None),
        (&[("retry-after", "-5")], None),
        (&[("retry-after-ms", "-5")], None),
        (&[("retry-after", "soon")], None),
        (&[("retry-after", "0")], None),
        (&[("retry-after-ms", "0")], None),
        (
            &[("retry-after-ms", "0"), ("retry-after", "7")],
            Some(seconds(7)),
        ),
        (&[("retry-after", "86400")], Some(seconds(3600))),
        (&[("retry-after-ms", "86400000")], Some(seconds(3600))),
        (&[("retry-after", &far)], Some(seconds(3600))),
    ];
    for (headers, expected) in cases {
        assert_eq!(classified(429, headers), retry(*expected), "{headers:?}");
    }
}

#[test]
fn quota_backoff_doubles_to_the_ceiling() {
    let f = fixture();
    for expected in [300, 600, 1200, 2400, 3600, 3600] {
        f.report(&RETRY_NONE);
        assert_eq!(f.cooling(), Some(seconds(expected)));
        f.clock.advance(seconds(expected));
        assert_eq!(f.cooling(), None);
    }
}

#[test]
fn ok_resets_the_backoff() {
    let f = fixture();
    f.report(&RETRY_NONE);
    f.clock.advance(seconds(300));

    f.report(&Outcome::Ok);
    f.report(&RETRY_NONE);

    assert_eq!(f.cooling(), Some(seconds(300)));
}

#[test]
fn retry_after_wins_over_backoff() {
    let f = fixture();
    f.report(&RETRY_NONE);
    f.clock.advance(seconds(300));

    f.report(&retry(Some(seconds(7))));
    assert_eq!(f.cooling(), Some(seconds(7)));
    f.clock.advance(seconds(7));
    f.report(&retry(Some(seconds(86_400))));

    assert_eq!(f.cooling(), Some(seconds(3600)));
}

#[test]
fn second_quota_report_while_cooling_is_ignored() {
    let f = fixture();
    f.report(&RETRY_NONE);
    f.clock.advance(seconds(10));

    f.report(&RETRY_NONE);
    f.report(&retry(Some(seconds(3600))));

    assert_eq!(f.cooling(), Some(seconds(290)));
    f.clock.advance(seconds(290));
    f.report(&RETRY_NONE);
    assert_eq!(f.cooling(), Some(seconds(600)));
}

#[test]
fn transient_cools_for_30_seconds_and_never_shortens() {
    let f = fixture();
    f.report(&Outcome::Transient);
    assert_eq!(f.cooling(), Some(seconds(30)));
    f.clock.advance(seconds(30));

    f.report(&RETRY_NONE);
    f.report(&Outcome::Transient);

    assert_eq!(f.cooling(), Some(seconds(300)));
}

#[test]
fn other_changes_nothing_and_clear_forgets() {
    let f = fixture();
    f.report(&Outcome::Other);
    assert_eq!(f.cooling(), None);

    f.report(&RETRY_NONE);
    f.pool.clear(f.one);
    assert_eq!(f.cooling(), None);
    f.report(&RETRY_NONE);

    assert_eq!(f.cooling(), Some(seconds(300)));
}

#[test]
fn confirmed_rejection_cools_in_memory_only() {
    let f = fixture();

    f.report(&Outcome::AuthRejected);
    assert_eq!(f.cooling(), None);
    f.pool.confirm_rejected(&[f.one, f.two]);

    assert_eq!(f.cooling(), Some(seconds(300)));
    assert_eq!(f.reason(), Some(CoolingReason::Rejected));
    assert_eq!(f.names(), ["one", "two"]);
    let stored = f.store.list_accounts(None).unwrap();
    assert!(stored.iter().all(|account| account.enabled));
    f.clock.advance(seconds(300));
    assert_eq!(f.reason(), None);
    assert_eq!(f.names(), ["one", "two"]);
}

#[test]
fn rejection_shares_the_quota_backoff_and_ok_resets_it() {
    let f = fixture();
    let confirm = || f.pool.confirm_rejected(&[f.one]);

    confirm();
    f.clock.advance(seconds(300));
    f.report(&RETRY_NONE);
    assert_eq!(f.cooling(), Some(seconds(600)));
    f.clock.advance(seconds(600));
    for expected in [1200, 2400, 3600, 3600] {
        confirm();
        assert_eq!(f.cooling(), Some(seconds(expected)));
        f.clock.advance(seconds(expected));
    }
    f.report(&Outcome::Ok);
    confirm();

    assert_eq!(f.cooling(), Some(seconds(300)));
}

#[test]
fn rejection_of_a_cooling_account_changes_nothing() {
    let f = fixture();
    f.report(&RETRY_NONE);
    f.clock.advance(seconds(10));

    f.pool.confirm_rejected(&[f.one]);

    assert_eq!(f.cooling(), Some(seconds(290)));
    assert_eq!(f.reason(), Some(CoolingReason::Quota));
    f.clock.advance(seconds(290));
    f.report(&RETRY_NONE);
    assert_eq!(f.cooling(), Some(seconds(600)));
}

#[test]
fn the_reason_is_that_of_the_cooldown_that_started() {
    let f = fixture();
    assert_eq!(f.reason(), None);

    f.report(&Outcome::Transient);
    assert_eq!(f.reason(), Some(CoolingReason::Transient));
    f.clock.advance(seconds(30));
    f.report(&RETRY_NONE);
    f.report(&Outcome::Transient);

    assert_eq!(f.reason(), Some(CoolingReason::Quota));
}

#[test]
fn candidates_put_resting_accounts_last_and_leave_out_disabled_ones() {
    let f = fixture();
    assert_eq!(f.names(), ["one", "two"]);

    f.report(&RETRY_NONE);
    assert_eq!(f.names(), ["two", "one"]);
    f.store.set_account_enabled(f.two, false, None).unwrap();
    assert_eq!(f.names(), ["one"]);
    f.store.set_account_enabled(f.one, false, None).unwrap();
    assert!(f.names().is_empty());
    assert!(f.pool.candidates("absent", None).unwrap().is_empty());
}

#[test]
fn resting_accounts_are_ordered_by_the_soonest_end() {
    let f = fixture();
    let three = f.store.add_account("prov", "three", b"3").unwrap().id;
    f.report(&retry(Some(seconds(100))));
    f.pool.report(three, &retry(Some(seconds(50)))).unwrap();

    assert_eq!(f.names(), ["two", "three", "one"]);
    f.pool.report(f.two, &retry(Some(seconds(200)))).unwrap();
    assert_eq!(f.names(), ["three", "one", "two"]);
    f.clock.advance(seconds(100));
    assert_eq!(f.names(), ["one", "three", "two"]);
}

#[test]
fn ok_ends_a_cooldown() {
    let f = fixture();
    f.report(&RETRY_NONE);

    f.report(&Outcome::Ok);

    assert_eq!(f.cooling(), None);
    assert_eq!(f.reason(), None);
}

fn session() -> SessionKey {
    let mut headers = HeaderMap::new();
    headers.insert("x-session-id", HeaderValue::from_static("s"));
    session_key(&headers).unwrap()
}

#[test]
fn a_bound_account_goes_first_unless_it_is_resting_or_disabled() {
    let f = fixture();
    let three = f.store.add_account("prov", "three", b"3").unwrap().id;
    let session = session();
    let names = || -> Vec<String> {
        let found = f.pool.candidates("prov", Some(&session)).unwrap();
        found.into_iter().map(|account| account.name).collect()
    };
    assert_eq!(names(), ["one", "two", "three"]);

    f.pool.bind("prov", &session, three);
    assert_eq!(names(), ["three", "one", "two"]);
    f.pool.report(three, &retry(Some(seconds(10)))).unwrap();
    assert_eq!(names(), ["one", "two", "three"]);
    f.clock.advance(seconds(10));
    assert_eq!(names(), ["three", "one", "two"]);
    f.store.set_account_enabled(three, false, None).unwrap();
    assert_eq!(names(), ["one", "two"]);
}
