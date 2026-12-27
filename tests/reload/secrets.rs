//! A request that waits through a reload which moves its provider: what is
//! written for the new destination is not sent to the old one, and what the old
//! one answers says nothing about the new one.

use tokio::net::TcpStream;

use crate::common::{Canned, FakeUpstream, TestGateway};
use crate::in_flight::{awaiting_body, awaiting_body_with, finish_body};
use crate::{admin, answered, call, ok, provider, reload};

async fn account_id(gateway: &TestGateway, name: &str) -> i64 {
    let accounts = gateway.store.list_accounts(None).await.unwrap();
    accounts.iter().find(|a| a.name == name).unwrap().id
}

async fn replace_secret(gateway: &TestGateway, name: &str, secret: &str) {
    let target = format!("/accounts/{}/secret", account_id(gateway, name).await);
    let body = format!("{{\"secret\":\"{secret}\"}}");
    let (status, body) = admin(gateway, "PUT", &target, &body).await;
    assert_eq!(status, 200, "{body}");
}

async fn add_account(gateway: &TestGateway, name: &str, secret: &str) {
    let body = format!("{{\"provider\":\"prov\",\"name\":\"{name}\",\"secret\":\"{secret}\"}}");
    let (status, body) = admin(gateway, "POST", "/accounts", &body).await;
    assert_eq!(status, 200, "{body}");
}

/// The account secrets `upstream` was sent, in order, however they were sent.
fn secrets(upstream: &FakeUpstream) -> Vec<String> {
    let sent = upstream.seen();
    sent.iter()
        .map(|seen| {
            let mut values = seen.values("x-api-key");
            values.extend(seen.values("authorization"));
            values.join(",")
        })
        .collect()
}

struct Setup {
    first: FakeUpstream,
    second: FakeUpstream,
    gateway: TestGateway,
    key: String,
}

/// A provider at `first`, with the accounts named, each holding `sk-<name>`.
async fn setup(accounts: &[&str]) -> Setup {
    let (first, second) = (FakeUpstream::start().await, FakeUpstream::start().await);
    let gateway = TestGateway::start(&provider("prov", &first, 1)).await;
    for name in accounts {
        gateway.account("prov", name, &format!("sk-{name}")).await;
    }
    let key = gateway.key("caller").await;
    Setup {
        first,
        second,
        gateway,
        key,
    }
}

impl Setup {
    async fn waiting(&self) -> TcpStream {
        awaiting_body(&self.gateway, &self.key).await
    }

    /// The three ways a destination is superseded.
    fn moved(&self) -> [String; 3] {
        let other_address = provider("prov", &self.second, 1);
        let other_auth =
            provider("prov", &self.first, 1).replacen("\n", "\nauth = \"bearer\"\n", 1);
        [other_address, other_auth, String::new()]
    }
}

#[tokio::test]
async fn a_secret_replaced_for_a_new_destination_is_not_sent_to_the_old_one() {
    for moved in 0..3 {
        let setup = setup(&["one"]).await;
        let waiting = setup.waiting().await;

        reload(&setup.gateway, &setup.moved()[moved]).await;
        replace_secret(&setup.gateway, "one", "sk-new").await;

        assert_eq!(finish_body(waiting).await, 503, "{moved}");
        assert!(secrets(&setup.first).is_empty(), "{moved}");
        assert!(secrets(&setup.second).is_empty(), "{moved}");
    }
}

#[tokio::test]
async fn an_account_added_for_a_new_destination_is_not_sent_to_the_old_one() {
    for moved in 0..3 {
        let setup = setup(&[]).await;
        let waiting = setup.waiting().await;

        reload(&setup.gateway, &setup.moved()[moved]).await;
        // A removed provider takes no account: it is back for that, elsewhere.
        if moved == 2 {
            reload(&setup.gateway, &setup.moved()[0]).await;
        }
        add_account(&setup.gateway, "late", "sk-late").await;

        assert_eq!(finish_body(waiting).await, 503, "{moved}");
        assert!(secrets(&setup.first).is_empty(), "{moved}");
    }
}

#[tokio::test]
async fn the_reply_in_hand_is_passed_on_when_the_accounts_left_are_new() {
    let setup = setup(&["one", "two"]).await;
    let waiting = setup.waiting().await;
    reload(&setup.gateway, &setup.moved()[0]).await;
    replace_secret(&setup.gateway, "two", "sk-new").await;
    setup.first.enqueue(Canned::new(429, &[], vec![]));

    assert_eq!(finish_body(waiting).await, 429);
    assert_eq!(secrets(&setup.first), ["sk-one"]);
}

#[tokio::test]
async fn a_new_secret_is_used_while_the_destination_stays() {
    let setup = setup(&["one"]).await;
    let waiting = setup.waiting().await;
    // Prices are no part of the destination.
    reload(&setup.gateway, &provider("prov", &setup.first, 2)).await;
    replace_secret(&setup.gateway, "one", "sk-new").await;
    setup.first.enqueue(ok());

    assert_eq!(finish_body(waiting).await, 200);
    assert_eq!(secrets(&setup.first), ["sk-new"]);
}

#[tokio::test]
async fn a_request_from_after_the_change_uses_the_new_secret() {
    let setup = setup(&["one"]).await;
    reload(&setup.gateway, &setup.moved()[0]).await;
    replace_secret(&setup.gateway, "one", "sk-new").await;
    setup.second.enqueue(ok());

    assert_eq!(call(&setup.gateway, &setup.key, "prov").await, 200);
    assert_eq!(secrets(&setup.second), ["sk-new"]);
}

/// Answers a held request from the old address with these statuses, after a
/// reload to another one. Returns the account the next request is sent with.
async fn after_old_replies(statuses: &[u16]) -> Vec<String> {
    let setup = setup(&["one", "two"]).await;
    let waiting = setup.waiting().await;
    reload(&setup.gateway, &setup.moved()[0]).await;
    for status in statuses {
        setup.first.enqueue(Canned::new(*status, &[], vec![]));
    }
    finish_body(waiting).await;
    assert_eq!(secrets(&setup.first).len(), statuses.len());
    setup.second.enqueue(ok());
    assert_eq!(call(&setup.gateway, &setup.key, "prov").await, 200);
    secrets(&setup.second)
}

#[tokio::test]
async fn a_refusal_from_a_superseded_destination_rests_nothing() {
    // A quota reply, then a refused credential that another account confirms.
    assert_eq!(after_old_replies(&[429, 200]).await, ["sk-one"]);
    assert_eq!(after_old_replies(&[401, 200]).await, ["sk-one"]);
}

#[tokio::test]
async fn a_superseded_request_binds_no_session() {
    let setup = setup(&["one", "two"]).await;
    let session = "x-session-id: S\r\n";
    let waiting = awaiting_body_with(&setup.gateway, &setup.key, session).await;
    reload(&setup.gateway, &setup.moved()[0]).await;
    setup.first.enqueue(Canned::new(429, &[], vec![]));
    setup.first.enqueue(ok());

    assert_eq!(finish_body(waiting).await, 200);
    assert_eq!(secrets(&setup.first), ["sk-one", "sk-two"]);

    // `two` answered it, at the old address: the session does not stay there.
    setup.second.enqueue(ok());
    let next = answered(&setup.gateway, &setup.second, &setup.key, Some("S")).await;
    assert_eq!(next, (200, "sk-one".to_string()));
}

#[tokio::test]
async fn a_superseded_destination_that_cannot_be_reached_rests_nothing() {
    let setup = setup(&["one", "two"]).await;
    // Nothing listens there.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let unreachable = format!("[providers.prov]\nbase_url = \"http://{address}\"\n");
    reload(&setup.gateway, &unreachable).await;
    let waiting = setup.waiting().await;
    reload(&setup.gateway, &setup.moved()[0]).await;

    assert_eq!(finish_body(waiting).await, 502);
    for name in ["one", "two"] {
        let id = account_id(&setup.gateway, name).await;
        assert!(setup.gateway.pool.cooling_until(id).is_none(), "{name}");
    }
}

#[tokio::test]
async fn a_success_from_a_superseded_destination_wakes_nothing() {
    let setup = setup(&["one"]).await;
    setup.first.enqueue(Canned::new(429, &[], vec![]));
    assert_eq!(call(&setup.gateway, &setup.key, "prov").await, 429);
    let waiting = setup.waiting().await;
    reload(&setup.gateway, &setup.moved()[0]).await;
    setup.first.enqueue(ok());

    assert_eq!(finish_body(waiting).await, 200);
    let id = account_id(&setup.gateway, "one").await;
    assert!(setup.gateway.pool.cooling_until(id).is_some());
}

#[tokio::test]
async fn a_superseded_request_disables_no_account() {
    let setup = setup(&[]).await;
    let gateway = &setup.gateway;
    gateway.account("prov", "broken", "sk-bad\nvalue").await;
    let waiting = setup.waiting().await;
    reload(&setup.gateway, &setup.moved()[0]).await;

    assert_eq!(finish_body(waiting).await, 503);
    let accounts = setup.gateway.store.list_accounts(None).await.unwrap();
    assert!(accounts[0].enabled);
}
