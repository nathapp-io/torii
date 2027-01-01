//! What must not take a good account out of use.

use std::io::Write;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;
use tracing::subscriber::NoSubscriber;

use super::*;

#[tokio::test]
async fn a_good_key_does_not_stay_resting_for_a_bad_request() {
    let s = setup(ON, &["one", "two"]).await;
    let pool = &s.gateway.pool;
    let check = s.round_with_held_check(&[401, 200], 200).await;
    assert_eq!(pool.cooling_reason(1), Some(CoolingReason::Rejected));
    check.send(()).unwrap();
    until("no rest", async || pool.cooling_reason(1).is_none()).await;

    // Another one at once is not checked.
    s.answer(&[401, 200]);
    assert_eq!(s.send().await, 200);

    a_moment().await;
    s.seen(5).await;
    assert_eq!(pool.doubt(1), None);
}

#[tokio::test]
async fn an_unclear_answer_proves_nothing() {
    let s = setup(ON, &["one", "two"]).await;
    for (round, status) in [404, 429, 500].into_iter().enumerate() {
        s.answer(&[401, 200, status]);
        assert_eq!(s.send().await, 200);
        s.seen(3 * (round + 1)).await;
        s.gateway.clock.advance(seconds(3600));
    }

    for count in 1..=2 {
        s.bad_round(count).await;
        s.gateway.clock.advance(seconds(3600));
    }
    assert!(s.account(1).await.enabled);
    s.answer(&[401, 200, 401]);
    assert_eq!(s.send().await, 200);

    s.disabled(1).await;
}

impl Setup {
    /// A round whose check waits for the test, once it has been sent.
    async fn round_with_held_check(&self, before: &[u16], check: u16) -> oneshot::Sender<()> {
        let already = self.upstream.seen().len();
        self.answer(before);
        let check = self.upstream.enqueue_held(Canned::new(check, &[], vec![]));
        assert_eq!(self.send().await, 200);
        self.seen(already + before.len() + 1).await;
        check
    }

    /// Two rounds, and a third whose check waits.
    async fn until_the_third_check(&self) -> oneshot::Sender<()> {
        self.bad_round(1).await;
        self.gateway.clock.advance(seconds(300));
        self.bad_round(2).await;
        self.gateway.clock.advance(seconds(600));
        self.round_with_held_check(&[401, 200], 401).await
    }
}

#[tokio::test]
async fn a_key_replaced_during_the_third_check_stays_enabled() {
    let s = setup(ON, &["one", "two"]).await;
    let check = s.until_the_third_check().await;
    let body = "{\"secret\":\"sk-new\"}";
    s.admin("PUT", "/accounts/1/secret", body).await;

    check.send(()).unwrap();

    a_moment().await;
    assert!(s.account(1).await.enabled);
    assert_eq!(s.gateway.pool.cooling_reason(1), None);
    assert_eq!(s.gateway.pool.doubt(1), None);
}

#[tokio::test]
async fn an_account_enabled_during_the_third_check_stays_enabled() {
    let s = setup(ON, &["one", "two"]).await;
    let check = s.until_the_third_check().await;
    s.admin("POST", "/accounts/1/enable", "").await;

    check.send(()).unwrap();

    a_moment().await;
    assert!(s.account(1).await.enabled);
    assert_eq!(s.gateway.pool.doubt(1), None);
}

#[tokio::test]
async fn a_provider_moved_during_the_third_check_loses_no_account() {
    let s = setup(ON, &["one", "two"]).await;
    let check = s.until_the_third_check().await;
    let config = s.gateway.home.path().join("config.toml");
    std::fs::write(config, toml("127.0.0.1:1", ON)).unwrap();
    s.gateway.gateway.reload().await.unwrap();

    check.send(()).unwrap();

    a_moment().await;
    assert!(s.account(1).await.enabled);
    assert_eq!(s.gateway.pool.doubt(1).unwrap().refused, 2);
}

/// torii does not know which header such a provider reads, so that a good key
/// may be refused for the header.
#[tokio::test]
async fn a_mirrored_key_is_tried_in_every_header() {
    let mirror = "test_path = \"models\"\ndisable_revoked = true\n";
    let s = setup(mirror, &["one", "two"]).await;
    s.answer(&[401, 200, 401, 200]);
    assert_eq!(s.send().await, 200);
    let pool = &s.gateway.pool;
    s.seen(4).await;
    until("no rest", async || pool.cooling_reason(1).is_none()).await;
    assert_eq!(s.secrets()[2..], ["Bearer sk-one", "sk-one"]);
    assert_eq!(pool.doubt(1), None);
    s.gateway.clock.advance(seconds(300));

    s.answer(&[401, 200, 401, 401, 401]);
    assert_eq!(s.send().await, 200);

    s.refused(1, 1).await;
    let last = s.upstream.seen().pop().unwrap();
    assert_eq!(last.values("x-goog-api-key"), ["sk-one"]);
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_log_names_the_account_and_neither_secret_nor_path() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // As in `tests/outage_log.rs`: a log site could be cached as disabled.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let s = setup(ON, &["one", "two"]).await;
    let check = s.until_the_third_check().await;

    check.send(()).unwrap();
    s.disabled(1).await;

    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let told = text.lines().filter(|line| line.contains("disabling"));
    let told: Vec<&str> = told.collect();
    assert_eq!(told.len(), 1, "{text}");
    assert!(told[0].contains("account_id=1"), "{text}");
    assert!(
        !text.contains("sk-one") && !text.contains("models"),
        "{text}"
    );
}
