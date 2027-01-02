//! Credentials the provider rejects or the gateway cannot use.

use std::time::Duration;

use torii::pool::CoolingReason;

use crate::common::{Canned, FakeUpstream, TestGateway};
use crate::{account, call, reply, secrets, setup, status, toml};

#[tokio::test]
async fn confirmed_401_cools_the_account_and_never_disables_it() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(reply(401));

    assert_eq!(status(&gateway, &key).await, 200);

    let one = account(&gateway, "one").await;
    assert!(one.enabled);
    assert_eq!(one.disabled_reason, None);
    assert_eq!(
        gateway.pool.cooling_reason(one.id),
        Some(CoolingReason::Rejected)
    );
    assert_eq!(status(&gateway, &key).await, 200);
    gateway.clock.advance(Duration::from_secs(300));
    // Refused and confirmed again, so it is cooling when the gateway restarts.
    upstream.enqueue(reply(401));
    assert_eq!(status(&gateway, &key).await, 200);
    let gateway = gateway.restart().await;
    assert_eq!(status(&gateway, &key).await, 200);

    assert_eq!(
        secrets(&upstream),
        ["sk-one", "sk-two", "sk-two", "sk-one", "sk-two", "sk-one"]
    );
}

#[tokio::test]
async fn all_accounts_401_disables_none_and_returns_the_401() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(401, &[], vec![b"first".to_vec()]));
    upstream.enqueue(Canned::new(401, &[], vec![b"second".to_vec()]));

    let got = call(&gateway, &key).await;

    assert_eq!(got.status(), 401);
    assert_eq!(got.text().await.unwrap(), "second");
    assert!(account(&gateway, "one").await.enabled);
    assert!(account(&gateway, "two").await.enabled);
    // Unconfirmed, so it is not cooled either.
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-two", "sk-one"]);
}

#[tokio::test]
async fn a_401_is_not_confirmed_by_a_later_reply_that_is_not_a_success() {
    for later in [400, 403, 429, 500] {
        let (upstream, gateway, key) = setup().await;
        upstream.enqueue(reply(401));
        // As often as a 500 is tried.
        for _ in 0..3 {
            upstream.enqueue(reply(later));
        }

        assert_eq!(status(&gateway, &key).await, later, "{later}");
        assert!(account(&gateway, "one").await.enabled, "{later}");
    }
}

#[tokio::test]
async fn single_account_401_is_not_disabled() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    upstream.enqueue(reply(401));

    assert_eq!(status(&gateway, &key).await, 401);

    assert!(account(&gateway, "one").await.enabled);
    assert_eq!(status(&gateway, &key).await, 200);
}

#[tokio::test]
async fn returns_403_unchanged_without_retry_or_state_change() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(403, &[("x-n", "no")], vec![b"denied".to_vec()]));

    let got = call(&gateway, &key).await;

    assert_eq!(got.status(), 403);
    assert_eq!(got.headers()["x-n"], "no");
    assert_eq!(got.text().await.unwrap(), "denied");
    assert!(account(&gateway, "one").await.enabled);
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-one"]);
}

/// Makes every later change to an account fail in the store.
async fn refuse_account_updates(gateway: &TestGateway) {
    gateway
        .db
        .execute(
            "CREATE TRIGGER refuse BEFORE UPDATE ON accounts
             BEGIN SELECT RAISE(FAIL, 'refused'); END;",
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE check_violation; END $$;
             CREATE TRIGGER refuse BEFORE UPDATE ON accounts
             FOR EACH ROW EXECUTE FUNCTION refuse();",
        )
        .await;
}

#[tokio::test]
async fn a_confirmed_401_does_not_need_a_writable_store() {
    let (upstream, gateway, key) = setup().await;
    refuse_account_updates(&gateway).await;
    upstream.enqueue(reply(401));

    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
}

#[tokio::test]
async fn a_failed_disable_of_an_unusable_secret_still_fails_over() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    gateway.account("prov", "broken", "sk-bad\nvalue").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    refuse_account_updates(&gateway).await;

    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-two"]);
}

#[tokio::test]
async fn account_with_unusable_secret_is_disabled_and_next_one_answers() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    gateway.account("prov", "newline", "sk-bad\nvalue").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;

    assert_eq!(status(&gateway, &key).await, 200);

    assert_eq!(secrets(&upstream), ["sk-two"]);
    let found = account(&gateway, "newline").await;
    assert!(!found.enabled);
    assert_eq!(
        found.disabled_reason.as_deref(),
        Some("stored secret is not usable as a header value")
    );
}

#[tokio::test]
async fn unopenable_secret_skips_the_account_without_disabling_it() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    // The restarted gateway makes itself a new master key.
    std::fs::remove_file(gateway.home.path().join("master.key")).unwrap();
    let gateway = gateway.restart().await;

    let got = call(&gateway, &key).await;

    assert_eq!(got.status(), 503);
    assert!(got.text().await.unwrap().contains("gateway_no_account"));
    assert!(upstream.seen().is_empty());
    for name in ["one", "two"] {
        let found = account(&gateway, name).await;
        assert!(found.enabled, "{name}");
        assert_eq!(found.disabled_reason, None, "{name}");
    }
}

/// The account is disabled in the store only if it still holds the secret that
/// was found unusable. A server only: the test has to see the write wait.
#[tokio::test]
async fn an_unusable_secret_that_was_replaced_meanwhile_disables_nothing() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    if !gateway.db.is_postgres() {
        return;
    }
    gateway.account("prov", "broken", "sk-bad\nvalue").await;
    gateway.account("prov", "two", "sk-two").await;
    let key = gateway.key("caller").await;
    let mut held = gateway.db.hold_writes("accounts").await;
    let replace = async {
        gateway.db.until_waiting("accounts", 1).await;
        held.execute("UPDATE accounts SET secret = 'replaced' WHERE name = 'broken'")
            .await;
        held.commit().await;
    };

    let (served, ()) = tokio::join!(status(&gateway, &key), replace);

    assert_eq!(served, 200);
    let found = account(&gateway, "broken").await;
    assert!(found.enabled);
    assert_eq!(found.disabled_reason, None);
}

/// Enabled after the request had taken the account: what the request read says
/// nothing about it any more. A server only: the test has to hold the read.
#[tokio::test]
async fn an_unusable_secret_read_before_an_enable_disables_nothing() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    if !gateway.db.is_postgres() {
        return;
    }
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "broken", "sk-bad\nvalue").await;
    let key = gateway.key("caller").await;
    let release = upstream.enqueue_held(Canned::new(500, &[("retry-after", "60")], vec![]));
    let broken = account(&gateway, "broken").await.id;
    let enable = async {
        let sent = async {
            while upstream.seen().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let sent = tokio::time::timeout(Duration::from_secs(30), sent).await;
        sent.expect("nothing was sent");
        let held = gateway.db.hold_accounts().await;
        release.send(()).unwrap();
        gateway.db.until_waiting("accounts", 1).await;
        // What `account enable` does once it has stored it.
        gateway.pool.clear(broken);
        held.release().await;
    };

    let (served, ()) = tokio::join!(status(&gateway, &key), enable);

    assert_eq!(served, 500);
    assert!(account(&gateway, "broken").await.enabled);
}
