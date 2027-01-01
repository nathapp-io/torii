//! An account whose key the provider refuses goes out of use, once requests of
//! torii's own have shown that it is the key.

mod common;
#[path = "revoked/doubtful.rs"]
mod doubtful;
#[path = "revoked/faults.rs"]
mod faults;
#[path = "revoked/meanwhile.rs"]
mod meanwhile;
#[path = "revoked/mirrored.rs"]
mod mirrored;

use std::time::Duration;

use common::{Canned, FakeUpstream, TestGateway};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::Instant;
use torii::clock::Clock;
use torii::pool::CoolingReason;
use torii::store::Account;

const ON: &str = "auth = \"x-api-key\"\ntest_path = \"models\"\ndisable_revoked = true\n";
const REASON: &str = "the provider refused its key; give it a new one with `torii account replace`";

struct Setup {
    upstream: FakeUpstream,
    gateway: TestGateway,
    key: String,
}

fn toml(address: impl std::fmt::Display, more: &str) -> String {
    format!("[providers.prov]\nbase_url = \"http://{address}/v1\"\n{more}")
}

/// With accounts of these names, whose secrets are `sk-<name>`.
async fn setup(more: &str, names: &[&str]) -> Setup {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, more)).await;
    for name in names {
        let secret = format!("sk-{name}");
        gateway.account("prov", name, &secret).await;
    }
    let key = gateway.key("caller").await;
    Setup {
        upstream,
        gateway,
        key,
    }
}

fn seconds(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// Waits for what a check does in the background, for a limited time.
async fn until(what: &str, mut holds: impl AsyncFnMut() -> bool) {
    let end = Instant::now() + seconds(10);
    while !holds().await {
        assert!(Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Long enough for a check that should not be, or does too much, to show.
async fn a_moment() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

impl Setup {
    fn answer(&self, statuses: &[u16]) {
        for status in statuses {
            self.upstream.enqueue(Canned::new(*status, &[], vec![]));
        }
    }

    /// Sends a request, and gives the status the caller gets.
    async fn send(&self) -> u16 {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = client
            .post(self.gateway.url("/p/prov/messages"))
            .header("x-api-key", &self.key)
            .body("{}");
        request.send().await.unwrap().status().as_u16()
    }

    /// The header values that carried a secret, by request.
    fn secrets(&self) -> Vec<String> {
        let seen = self.upstream.seen();
        let of = |name: &'static str| {
            move |one: &common::Seen| one.values(name).first().map(ToString::to_string)
        };
        seen.iter()
            .map(|one| {
                of("x-api-key")(one)
                    .or_else(|| of("authorization")(one))
                    .or_else(|| of("x-goog-api-key")(one))
                    .unwrap_or_default()
            })
            .collect()
    }

    async fn seen(&self, count: usize) {
        until("the requests", async || self.upstream.seen().len() >= count).await;
        assert_eq!(self.upstream.seen().len(), count);
    }

    async fn refused(&self, id: i64, count: u32) {
        let what = format!("{count} refused checks of {id}");
        until(&what, async || {
            let doubt = self.gateway.pool.doubt(id);
            doubt.map_or(0, |doubt| doubt.refused) == count
        })
        .await;
    }

    async fn account(&self, id: i64) -> Account {
        let accounts = self.gateway.store.list_accounts(None).await.unwrap();
        accounts.into_iter().find(|one| one.id == id).unwrap()
    }

    async fn disabled(&self, id: i64) {
        until("disabled", async || !self.account(id).await.enabled).await;
        let reason = self.account(id).await.disabled_reason;
        assert_eq!(reason.as_deref(), Some(REASON));
    }

    /// `one` is refused, `two` serves the caller, and the check of `one` is
    /// refused as well.
    async fn bad_round(&self, count: u32) {
        self.answer(&[401, 200, 401]);
        assert_eq!(self.send().await, 200);
        self.refused(1, count).await;
    }

    async fn admin(&self, method: &str, target: &str, body: &str) {
        let socket = self.gateway.home.path().join("admin.sock");
        let mut stream = UnixStream::connect(socket).await.unwrap();
        let request = format!(
            "{method} {target} HTTP/1.1\r\nhost: torii\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    }
}

#[tokio::test]
async fn a_key_refused_three_times_is_disabled() {
    let s = setup(ON, &["one", "two"]).await;
    s.bad_round(1).await;
    s.gateway.clock.advance(seconds(300));
    s.bad_round(2).await;
    assert!(s.account(1).await.enabled);
    s.gateway.clock.advance(seconds(600));

    s.answer(&[401, 200, 401]);
    assert_eq!(s.send().await, 200);

    s.disabled(1).await;
    assert!(s.account(2).await.enabled);
    let round = ["sk-one", "sk-two", "sk-one"];
    assert_eq!(s.secrets(), [round, round, round].concat());
    let check = &s.upstream.seen()[2];
    let sent = (check.method.as_str(), check.path_and_query.as_str());
    assert_eq!(sent, ("GET", "/v1/models"));
}

#[tokio::test]
async fn nothing_is_checked_unless_the_config_asks() {
    let off = "auth = \"x-api-key\"\ntest_path = \"models\"\n";
    let s = setup(off, &["one", "two"]).await;
    s.answer(&[401, 200]);

    assert_eq!(s.send().await, 200);

    a_moment().await;
    s.seen(2).await;
}

#[tokio::test]
async fn the_only_account_is_never_disabled() {
    let s = setup(ON, &["one"]).await;
    for count in 1..=4 {
        s.answer(&[401, 401]);
        assert_eq!(s.send().await, 401);
        s.refused(1, count).await;
        s.gateway.clock.advance(seconds(300));
    }

    a_moment().await;
    assert!(s.account(1).await.enabled);
}

#[tokio::test]
async fn no_account_is_disabled_while_all_are_refused() {
    let s = setup(ON, &["one", "two"]).await;
    for count in 1..=4 {
        s.answer(&[401; 4]);
        assert_eq!(s.send().await, 401);
        s.refused(1, count).await;
        s.refused(2, count).await;
        s.gateway.clock.advance(seconds(300));
    }

    a_moment().await;
    assert!(s.account(1).await.enabled && s.account(2).await.enabled);
}

#[tokio::test]
async fn a_key_refused_with_403_rests_and_is_not_disabled() {
    let s = setup(ON, &["one", "two"]).await;
    // The other one works, so that only the 403 speaks against disabling.
    let pool = &s.gateway.pool;
    for count in 1..=3 {
        s.answer(&[403, 403]);
        assert_eq!(s.send().await, 403);
        s.refused(1, count).await;
        pool.report(pool.taken(2), &torii::pool::Outcome::Ok)
            .unwrap();
        if count < 3 {
            assert_eq!(pool.cooling_reason(1), None);
            s.gateway.clock.advance(seconds(300));
        }
    }

    until("a rest", async || pool.cooling_reason(1).is_some()).await;
    assert_eq!(pool.cooling_reason(1), Some(CoolingReason::KeyRefused));
    let ends = s.gateway.clock.now() + seconds(300);
    assert_eq!(pool.cooling_until(1), Some(ends));
    assert!(s.account(1).await.enabled);
    assert_eq!(s.send().await, 200);
    assert_eq!(s.secrets().pop().unwrap(), "sk-two");
}

#[tokio::test]
async fn a_check_leaves_no_usage() {
    let s = setup(ON, &["one", "two"]).await;
    s.bad_round(1).await;

    assert!(s.gateway.store.flush(seconds(10)).await);

    let rows = s.gateway.db.rows("SELECT status FROM ledger").await;
    assert_eq!(rows.len(), 1);
}
