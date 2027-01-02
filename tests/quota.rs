//! What a provider answers for the accounts' own limits: asked for, listed, and
//! dropped when it no longer holds.

#[path = "quota/choice.rs"]
mod choice;
mod common;
#[path = "quota/meanwhile.rs"]
mod meanwhile;

use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use common::{Canned, FakeUpstream, TestGateway};
use serde_json::Value;
use torii::quota::Asking;
use tower::ServiceExt;

/// The clock is at 2027-01-15, 08:00:00 UTC.
fn usage(percent: u32) -> Canned {
    let body = format!(
        r#"{{"usage":{{"rolling":{{"status":"ok","percent":{percent},"resetsAt":"2027-01-15T13:00:00.000Z"}}}}}}"#
    );
    Canned::new(200, &[], vec![body.into_bytes()])
}

async fn listed(gateway: &TestGateway) -> Vec<Value> {
    let app = torii::admin::build_admin_app(gateway.gateway.clone());
    let request = Request::get("/status").body(Body::empty()).unwrap();
    let response = app.oneshot(request).await.unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX);
    serde_json::from_slice(&body.await.unwrap()).unwrap()
}

/// The percentages of the account at `at`.
async fn percent(gateway: &TestGateway, at: usize) -> Vec<u64> {
    let quota = listed(gateway).await[at]["quota"].clone();
    let quota = quota.as_array().cloned().unwrap_or_default();
    let percent = quota.iter().map(|one| one["percent"].as_u64().unwrap());
    percent.collect()
}

fn toml(upstream: &FakeUpstream) -> String {
    format!(
        "[providers.prov]\nbase_url = \"http://{}/api\"\nauth = \"bearer\"\n\
         quota_path = \"go/v1/usage\"\n",
        upstream.addr
    )
}

async fn until_asked(upstream: &FakeUpstream, times: usize) {
    let asked = async {
        while upstream.seen().len() < times {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let asked = tokio::time::timeout(Duration::from_secs(10), asked).await;
    asked.expect("it is asked for");
}

async fn setup(names: &[&str]) -> (FakeUpstream, TestGateway) {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(&upstream)).await;
    for name in names {
        gateway.account("prov", name, &format!("sk-{name}")).await;
    }
    (upstream, gateway)
}

#[tokio::test]
async fn every_enabled_account_is_asked_for_with_its_own_secret() {
    let (upstream, gateway) = setup(&["one", "off", "two"]).await;
    let off = gateway.store.list_accounts(None).await.unwrap()[1].id;
    let disabled = gateway.store.set_account_enabled(off, false, None).await;
    assert!(disabled.unwrap());
    upstream.enqueue(usage(30));
    upstream.enqueue(usage(85));

    Asking::default().round(&gateway.state).await;

    let seen = upstream.seen();
    let asked: Vec<_> = seen
        .iter()
        .map(|one| (one.path_and_query.as_str(), one.values("authorization")))
        .collect();
    let path = "/api/go/v1/usage";
    assert_eq!(
        asked,
        [(path, vec!["Bearer sk-one"]), (path, vec!["Bearer sk-two"])]
    );
    let status = listed(&gateway).await;
    let quota = serde_json::json!([{
        "limit": "5h",
        "percent": 30,
        "resets": "2027-01-15T13:00:00Z",
        "seen": "2027-01-15T08:00:00Z",
    }]);
    assert_eq!(status[0]["quota"], quota);
    assert_eq!(status[1].get("quota"), None, "nothing is known of it");
    assert_eq!(percent(&gateway, 2).await, [85]);
}

#[tokio::test]
async fn a_bad_answer_keeps_the_last_numbers_and_harms_no_account() {
    let (upstream, gateway) = setup(&["one", "two"]).await;
    let mut asking = Asking::default();
    upstream.enqueue(usage(30));
    upstream.enqueue(usage(40));
    asking.round(&gateway.state).await;

    let long = vec![b' '; 65 * 1024];
    for bad in [
        Canned::new(401, &[], vec![]),
        Canned::new(429, &[("retry-after", "600")], vec![]),
        Canned::new(302, &[("location", "/elsewhere")], vec![]),
        Canned::new(200, &[], vec![b"<html>".to_vec()]),
        Canned::new(200, &[], vec![long]),
    ] {
        upstream.enqueue(bad);
        upstream.enqueue(usage(41));
        asking.round(&gateway.state).await;

        assert_eq!(percent(&gateway, 0).await, [30]);
        assert_eq!(percent(&gateway, 1).await, [41], "the next one is asked");
        for account in listed(&gateway).await {
            assert_eq!(account["state"], "active");
        }
    }
}

#[tokio::test]
async fn an_answer_that_never_ends_holds_up_the_next_account_for_10_seconds_only() {
    let (upstream, gateway) = setup(&["one", "two"]).await;
    upstream.enqueue_hanging(Canned::new(200, &[], vec![b"{".to_vec()]));
    upstream.enqueue(usage(41));

    let mut asking = Asking::default();
    tokio::time::timeout(Duration::from_secs(20), asking.round(&gateway.state))
        .await
        .expect("it waits for the whole reply");

    assert!(percent(&gateway, 0).await.is_empty());
    assert_eq!(percent(&gateway, 1).await, [41]);
}

#[tokio::test]
async fn a_limit_that_has_reset_is_no_longer_shown() {
    let (upstream, gateway) = setup(&["one"]).await;
    upstream.enqueue(usage(30));
    Asking::default().round(&gateway.state).await;

    gateway.clock.advance(Duration::from_secs(5 * 3600 - 1));
    assert_eq!(percent(&gateway, 0).await, [30]);
    gateway.clock.advance(Duration::from_secs(1));
    assert!(percent(&gateway, 0).await.is_empty());
}

#[tokio::test]
async fn a_new_secret_begins_with_nothing_known_also_for_an_answer_under_way() {
    let (upstream, gateway) = setup(&["one"]).await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    upstream.enqueue(usage(30));
    Asking::default().round(&gateway.state).await;
    let release = upstream.enqueue_held(usage(90));
    let state = gateway.state.clone();
    let round = tokio::spawn(async move { Asking::default().round(&state).await });
    until_asked(&upstream, 2).await;

    gateway.pool.clear(id);
    assert!(percent(&gateway, 0).await.is_empty());
    release.send(()).unwrap();
    round.await.unwrap();

    assert!(percent(&gateway, 0).await.is_empty());
}

#[tokio::test]
async fn a_rest_and_its_end_leave_the_numbers() {
    let (upstream, gateway) = setup(&["one"]).await;
    upstream.enqueue(usage(30));
    Asking::default().round(&gateway.state).await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    let pool = &gateway.pool;
    for outcome in [torii::pool::Outcome::Transient, torii::pool::Outcome::Ok] {
        pool.report(pool.taken(id), &outcome).unwrap();
        assert_eq!(percent(&gateway, 0).await, [30]);
    }
}

/// As a key's spending limit is taken off.
#[tokio::test]
async fn an_account_that_has_no_limits_any_more_shows_none() {
    let (upstream, gateway) = setup(&["one"]).await;
    let key = |budgets: &str| {
        let body = format!("{{\"data\":{{\"budgets\":[{budgets}]}}}}");
        Canned::new(200, &[], vec![body.into_bytes()])
    };
    let budget = r#"{"limit_usd":20,"spend_usd":5,"reset_interval":null,"resets_at":null}"#;
    upstream.enqueue(key(budget));
    upstream.enqueue(key(""));
    let mut asking = Asking::default();

    asking.round(&gateway.state).await;
    let quota = listed(&gateway).await[0]["quota"].clone();
    asking.round(&gateway.state).await;

    let seen = "2027-01-15T08:00:00Z";
    let expected = serde_json::json!([{"limit": "total", "percent": 25, "seen": seen}]);
    assert_eq!(quota, expected);
    assert!(percent(&gateway, 0).await.is_empty());
}
