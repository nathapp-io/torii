//! Failure of the provider retry, rather than of the issuer exchange.

use super::*;
use torii::pool::CoolingReason;

#[tokio::test]
async fn a_provider_retry_timeout_preserves_the_original_401_and_rests_the_account() {
    let issuer = FakeUpstream::start().await;
    let upstream = FakeUpstream::start().await;
    let config = format!("{}idle_timeout_secs = 1\n", config(&issuer, &upstream));
    let gateway = TestGateway::start(&config).await;
    let key = gateway.key("caller").await;
    sign_in(&gateway, &issuer, "one", "old", 3600).await;
    gateway.clock.advance(ELEVEN);
    let new = jwt("new");
    issuer.enqueue(renewed(&new, "r-new"));
    upstream.enqueue(unauthorized());
    let _held = upstream.enqueue_held(ok());

    let response = client()
        .post(gateway.url(PATH))
        .bearer_auth(&key)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    assert_eq!(
        response.text().await.unwrap(),
        json!({"error": "revoked"}).to_string()
    );
    assert_eq!(refreshes(&issuer), 1);
    assert_eq!(bearers(&upstream).len(), 2);
    assert_eq!(bearers(&upstream)[1], format!("Bearer {new}"));
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    assert_eq!(
        gateway.pool.cooling_reason(id),
        Some(CoolingReason::Transient)
    );
}

#[tokio::test]
async fn refused_replacement_is_not_retried_or_used_by_a_peer_after_claim_expiry() {
    use torii::chatgpt::{refresh, tokens::ChatGptTokens};
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 3600).await;
    let held = s.upstream.enqueue_held(unauthorized());
    let sent = spawn_send(&s.gateway, &s.key);
    until_seen(&s.upstream, 1).await;
    sign_in(&s.gateway, &s.issuer, "one", "replacement", 3600).await;
    let peer = s.gateway.second(&config(&s.issuer, &s.upstream)).await;
    let state = &s.gateway.state;
    // Long enough for a second try of each write, which is refused too.
    for gateway in [&s.gateway, &peer] {
        gateway
            .state
            .chatgpt
            .refreshes
            .wait_at_most(refresh::Waits {
                peer: Duration::from_secs(1),
                write: Duration::from_secs(2),
            });
    }
    let account = state.store.list_accounts(None).await.unwrap().remove(0);
    let id = account.id;
    let sealed = state.store.account_secret(id).await.unwrap();
    let opened = state.master.open(&account, &sealed).unwrap();
    let tokens = ChatGptTokens::from_json(&opened).unwrap();
    s.gateway.db.execute(
        "CREATE TRIGGER no_marker BEFORE INSERT ON refresh_claims WHEN NEW.holder = 'ended'
         BEGIN SELECT RAISE(ABORT, 'refused'); END;
         CREATE TRIGGER no_disable BEFORE UPDATE OF enabled ON accounts
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER no_marker BEFORE INSERT OR UPDATE ON refresh_claims
         FOR EACH ROW WHEN (NEW.holder = 'ended') EXECUTE FUNCTION refuse();
         CREATE TRIGGER no_disable BEFORE UPDATE OF enabled ON accounts
         FOR EACH ROW EXECUTE FUNCTION refuse();"
    ).await;
    s.issuer
        .enqueue(reply(400, json!({"error": "invalid_grant"})));
    assert_eq!(
        refresh::refresh(state, &account, &sealed, tokens).await,
        refresh::Outcome::Ended
    );
    held.send(()).unwrap();
    assert_eq!(sent.await.unwrap(), 401);
    assert_eq!(
        s.upstream.seen().len(),
        1,
        "retried a locally refused replacement"
    );

    peer.clock.advance(Duration::from_secs(91));
    assert_eq!(send(&peer, &s.key).await, 503);
    assert_eq!(
        s.upstream.seen().len(),
        1,
        "peer reused a fresh refused token"
    );
    let now = 1_800_000_091_000;
    assert!(
        !peer
            .store
            .claim_refresh(id, "peer", now, now + 90_000)
            .await
            .unwrap()
    );
    s.gateway
        .db
        .execute(
            "DROP TRIGGER no_marker; DROP TRIGGER no_disable;",
            "DROP TRIGGER no_marker ON refresh_claims; DROP TRIGGER no_disable ON accounts;",
        )
        .await;
    // Recovery reconciles even after both foreground retry windows expired.
    let deadline = Instant::now() + LIMIT;
    while state.store.list_accounts(None).await.unwrap()[0].enabled {
        assert!(Instant::now() < deadline, "refusal was not reconciled");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(send(&peer, &s.key).await, 503);
    sign_in(&s.gateway, &s.issuer, "one", "recovered", 3600).await;
    assert_eq!(send(&peer, &s.key).await, 200);
}

#[tokio::test]
async fn a_401_waits_for_a_peer_exchange_and_reports_the_replacement_generation() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "one", "old", 1000).await;
    s.gateway.clock.advance(ELEVEN);
    let held = s.upstream.enqueue_held(unauthorized());
    let sent = spawn_send(&s.gateway, &s.key);
    until_seen(&s.upstream, 1).await;
    let peer = s.gateway.second(&config(&s.issuer, &s.upstream)).await;
    peer.clock.advance(ELEVEN + Duration::from_secs(100));
    let at = s.issuer.seen().len();
    let release = s.issuer.enqueue_held(renewed(&jwt("new"), "r-new"));
    let other = spawn_send(&peer, &s.key);
    until_seen(&s.issuer, at + 1).await;
    held.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.upstream.seen().len(), 1);
    s.upstream.enqueue(reply(429, json!({})));
    s.upstream.enqueue(reply(429, json!({})));
    release.send(()).unwrap();
    assert_eq!(other.await.unwrap(), 429);
    assert_eq!(sent.await.unwrap(), 429);
    assert_eq!(refreshes(&s.issuer), 1);
    let id = s.gateway.store.list_accounts(None).await.unwrap()[0].id;
    assert_eq!(
        s.gateway.pool.cooling_reason(id),
        Some(CoolingReason::Quota)
    );
}
