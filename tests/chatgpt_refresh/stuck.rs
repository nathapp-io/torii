//! A fence that a process has left behind when it ended.

use super::*;
use torii::chatgpt::refresh::{Outcome, Waits, refresh};

const PEER: Duration = Duration::from_secs(1);

/// The account `one`, fenced by a holder that is no more.
async fn stuck() -> (Setup, i64) {
    let s = setup().await;
    s.gateway.state.chatgpt.refreshes.wait_at_most(Waits {
        peer: PEER,
        write: PEER,
    });
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    let id = account_id(&s.gateway).await;
    let store = &s.gateway.store;
    let sealed = store.account_secret(id).await.unwrap();
    let now = s.gateway.clock_millis();
    let claimed = store.claim_refresh(id, "gone", now, now + 90_000).await;
    assert!(claimed.unwrap());
    assert!(store.fence_refresh(id, "gone", &sealed, now).await.unwrap());
    (s, id)
}

async fn listed(gateway: &TestGateway) -> Value {
    let app = torii::admin::build_admin_app(gateway.gateway.clone());
    let request = Request::get("/accounts").body(Body::empty()).unwrap();
    let reply = app.oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX).await;
    let accounts: Value = serde_json::from_slice(&bytes.unwrap()).unwrap();
    accounts[0].clone()
}

#[tokio::test]
async fn only_the_first_request_waits_for_a_fence_that_nobody_ends() {
    let (s, id) = stuck().await;
    assert_eq!(send(&s.gateway, &s.key).await, 503);

    let started = Instant::now();
    assert_eq!(send(&s.gateway, &s.key).await, 503);

    assert!(started.elapsed() < PEER / 2, "{:?}", started.elapsed());
    assert!(s.upstream.seen().is_empty());
    // Whoever had it was only slow.
    s.gateway.store.release_refresh(id, "gone").await.unwrap();
    assert_eq!(send(&s.gateway, &s.key).await, 200);
}

#[tokio::test]
async fn only_the_first_request_waits_when_the_tokens_have_expired_too() {
    let (s, id) = stuck().await;
    s.gateway.clock.advance(EXPIRED);
    assert_eq!(send(&s.gateway, &s.key).await, 503);
    // Past the hold after a refresh that failed.
    s.gateway.clock.advance(Duration::from_secs(31));

    let started = Instant::now();
    assert_eq!(send(&s.gateway, &s.key).await, 503);

    assert!(started.elapsed() < PEER / 2, "{:?}", started.elapsed());
    assert_eq!(refreshes(&s.issuer), 0);
    s.gateway.store.release_refresh(id, "gone").await.unwrap();
    s.gateway.clock.advance(Duration::from_secs(31));
    s.issuer.enqueue(renewed(&jwt("new"), "r-new"));
    assert_eq!(send(&s.gateway, &s.key).await, 200);
}

#[tokio::test]
async fn a_stuck_account_is_listed_as_one_until_it_is_signed_in_again() {
    let (s, _) = stuck().await;

    let account = listed(&s.gateway).await;

    assert_eq!(account["state"], "stuck");
    let reason = account["reason"].as_str().unwrap();
    assert!(reason.contains("torii account login"), "{reason}");
    sign_in(&s.gateway, &s.issuer, "again", 3600).await;
    assert_eq!(listed(&s.gateway).await["state"], "active");
    assert_eq!(send(&s.gateway, &s.key).await, 200);
}

#[tokio::test]
async fn a_refresh_under_way_is_not_listed_as_stuck() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 240).await;
    let before = s.issuer.seen().len();
    let release = s.issuer.enqueue_held(renewed(&jwt("new"), "r-new"));
    let sent = spawn_send(&s.gateway, &s.key);
    until_seen(&s.issuer, before + 1).await;

    assert_eq!(listed(&s.gateway).await["state"], "active");

    release.send(()).unwrap();
    assert_eq!(sent.await.unwrap(), 200);
}

/// A process that ended before would leave the fence behind.
#[tokio::test]
async fn a_stop_waits_until_the_fence_is_gone_too() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    let store = s.gateway.store.clone();
    let account = store.list_accounts(None).await.unwrap().remove(0);
    let id = account.id;
    let sealed = store.account_secret(id).await.unwrap();
    let tokens = stored(&s.gateway).await.unwrap();
    let before = s.issuer.seen().len();
    let answer = s.issuer.enqueue_held(reply(503, json!({})));
    let state = s.gateway.state.clone();
    let run = tokio::spawn(async move { refresh(&state, &account, &sealed, tokens).await });
    until_seen(&s.issuer, before + 1).await;
    let db = &s.gateway.db;
    let held = match db.is_postgres() {
        true => db.hold_writes("refresh_claims").await,
        // It holds every table there.
        false => db.hold_ledger().await,
    };
    answer.send(()).unwrap();

    let refreshes = &s.gateway.state.chatgpt.refreshes;
    assert!(!refreshes.settled(Duration::from_millis(700)).await);

    held.release().await;
    assert!(refreshes.settled(Duration::from_secs(10)).await);
    assert!(!store.account_state(id).await.unwrap().unwrap().2);
    assert_eq!(run.await.unwrap(), Outcome::FailedForNow);
}

/// Another instance that was slow once is waited for the next time.
#[tokio::test]
async fn a_fence_that_ended_late_does_not_count_against_a_later_one() {
    let (s, id) = stuck().await;
    let store = &s.gateway.store;
    assert_eq!(send(&s.gateway, &s.key).await, 503);
    store.release_refresh(id, "gone").await.unwrap();
    assert_eq!(send(&s.gateway, &s.key).await, 200);
    let sealed = store.account_secret(id).await.unwrap();
    let now = s.gateway.clock_millis();
    let claimed = store.claim_refresh(id, "peer", now, now + 90_000).await;
    assert!(claimed.unwrap());
    let fenced = store.fence_refresh(id, "peer", &sealed, now).await;
    assert!(fenced.unwrap());

    let sent = spawn_send(&s.gateway, &s.key);
    tokio::time::sleep(PEER / 3).await;
    store.release_refresh(id, "peer").await.unwrap();

    assert_eq!(sent.await.unwrap(), 200);
}

/// It runs out by itself, unlike a fence.
#[tokio::test]
async fn an_ordinary_claim_is_waited_for_also_after_a_fence_was_not() {
    let (s, id) = stuck().await;
    let store = &s.gateway.store;
    assert_eq!(send(&s.gateway, &s.key).await, 503);
    store.release_refresh(id, "gone").await.unwrap();
    s.gateway.clock.advance(EXPIRED);
    let now = s.gateway.clock_millis();
    let claimed = store.claim_refresh(id, "peer", now, now + 90_000).await;
    assert!(claimed.unwrap());
    s.issuer.enqueue(renewed(&jwt("new"), "r-new"));

    let sent = spawn_send(&s.gateway, &s.key);
    tokio::time::sleep(PEER / 3).await;
    store.release_refresh(id, "peer").await.unwrap();

    assert_eq!(sent.await.unwrap(), 200);
}
