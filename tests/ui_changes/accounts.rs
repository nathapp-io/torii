//! Accounts: their order, and waking them.

use std::time::Duration;

use torii::pool::Outcome;

use crate::operator::*;

#[tokio::test]
async fn moving_an_account_keeps_all_of_them() {
    let operator = Operator::open().await;
    let first = operator.account("prov", "first").await;
    let second = operator.account("prov", "second").await;
    let token = operator.token("accounts").await;
    operator.account("prov", "third").await;

    let down = format!("accounts/{first}/down");
    let reply = operator.send(&down, &token, &[]).await;

    assert_eq!(operator.led_to(&reply), "accounts");
    assert_eq!(operator.names().await, ["second", "first", "third"]);

    // At once, each with a page of its own.
    let third = operator.find("accounts", "name", "third").await.unwrap();
    let up = format!("accounts/{}/up", third["id"]);
    let other = format!("accounts/{second}/down");
    let tokens = (
        operator.token("accounts").await,
        operator.token("accounts").await,
    );
    let (one, two) = tokio::join!(
        operator.send(&up, &tokens.0, &[]),
        operator.send(&other, &tokens.1, &[]),
    );
    assert_eq!((one.status, two.status), (303, 303));
    let mut names = operator.names().await;
    names.sort();
    assert_eq!(names, ["first", "second", "third"]);
}

#[tokio::test]
async fn moving_past_either_end_changes_nothing() {
    let (log, _guard) = capture();
    let operator = Operator::open().await;
    let first = operator.account("prov", "first").await;
    let last = operator.account("prov", "last").await;

    for route in [
        format!("accounts/{first}/up"),
        format!("accounts/{last}/down"),
    ] {
        let reply = operator.post(&route, &[]).await;
        assert_eq!(operator.led_to(&reply), "accounts");
    }

    assert_eq!(log.changes(), Vec::<String>::new());
    assert_eq!(operator.names().await, ["first", "last"]);
}

#[tokio::test]
async fn enabling_also_ends_a_rest() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let pool = &operator.ui.gateway.pool;
    let quota = Outcome::Quota {
        retry_after: Some(Duration::from_secs(3600)),
    };
    pool.report(pool.taken(id), &quota).unwrap();

    let body = operator.page("accounts").await;
    assert!(body.contains("Enable also ends a rest."), "{body}");
    let reply = operator.post(&format!("accounts/{id}/enable"), &[]).await;
    let page = operator.page(&operator.led_to(&reply)).await;

    assert!(page.contains("Any rest it had is over."), "{page}");
    let account = operator.find("accounts", "name", "first").await.unwrap();
    assert_eq!(account["state"], "active");
}

#[tokio::test]
async fn an_account_without_a_secret_is_not_offered_to_enable() {
    let operator = Operator::open().await;
    operator
        .ui
        .gateway
        .db
        .add_account("prov", "empty", b"")
        .await;
    let account = operator.find("accounts", "name", "empty").await.unwrap();
    let route = format!("accounts/{}/enable", account["id"]);

    let body = operator.page("accounts").await;
    assert!(!body.contains(&route), "{body}");

    let reply = operator.post(&route, &[]).await;
    assert_eq!(reply.status, 409, "{}", reply.body);
    let alert = between(&reply.body, "role=\"alert\"", "</div>");
    assert!(alert.contains("The account has no secret"), "{alert}");
}
