//! Outcomes from credentials selected after a concurrent sign-in.

use super::*;
use torii::pool::CoolingReason;

#[tokio::test]
async fn fresh_tokens_selected_after_waiting_are_checked_against_the_destination() {
    for moved in [false, true] {
        let s = setup().await;
        sign_in(&s.gateway, &s.issuer, "old", 3600).await;
        let id = account_id(&s.gateway).await;
        let sealed = s.gateway.store.account_secret(id).await.unwrap();
        let now = s.gateway.clock_millis();
        assert!(
            s.gateway
                .store
                .claim_refresh(id, "peer", now, now + 90_000)
                .await
                .unwrap()
        );
        assert!(
            s.gateway
                .store
                .fence_refresh(id, "peer", &sealed, now)
                .await
                .unwrap()
        );

        // Poll this request in place: it has captured the old destination and
        // entered selected(), waiting for the peer's fenced exchange.
        let request = Request::post(PATH)
            .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                12345,
            ))))
            .header("authorization", format!("Bearer {}", s.key))
            .body(Body::from("{}"))
            .unwrap();
        let sent = s.gateway.app.clone().oneshot(request);
        tokio::pin!(sent);
        assert!(
            tokio::time::timeout(Duration::from_millis(500), &mut sent)
                .await
                .is_err()
        );
        let other = FakeUpstream::start().await;
        let destination = if moved { &other } else { &s.upstream };
        std::fs::write(
            s.gateway.home.path().join("config.toml"),
            config(&s.issuer, destination),
        )
        .unwrap();
        s.gateway.gateway.reload().await.unwrap();
        let signed = sign_in(&s.gateway, &s.issuer, "signed", 3600).await;

        let status = tokio::time::timeout(LIMIT, sent)
            .await
            .unwrap()
            .unwrap()
            .status()
            .as_u16();
        assert_eq!(status, if moved { 503 } else { 200 }, "moved={moved}");
        if moved {
            assert!(s.upstream.seen().is_empty());
            assert!(other.seen().is_empty());
        } else {
            assert_eq!(bearers(&s.upstream), [format!("Bearer {signed}")]);
        }
        // Requests arriving after the reload may use the replacement.
        assert_eq!(send(&s.gateway, &s.key).await, 200);
        assert_eq!(
            bearers(destination).last().unwrap(),
            &format!("Bearer {signed}")
        );
        assert_eq!(refreshes(&s.issuer), 0);
    }
}

#[tokio::test]
async fn a_sign_in_during_refresh_keeps_the_replacement_tokens_quota_cooldown() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 240).await;
    let release = s
        .issuer
        .enqueue_held(renewed(&jwt("refreshed"), "r-refreshed"));
    let before = s.issuer.seen().len();
    let sent = spawn_send(&s.gateway, &s.key);
    until_seen(&s.issuer, before + 1).await;
    let signed = sign_in(&s.gateway, &s.issuer, "signed", 3600).await;
    s.upstream.enqueue(reply(429, json!({})));
    release.send(()).unwrap();

    assert_eq!(sent.await.unwrap(), 429);
    assert_eq!(bearers(&s.upstream), [format!("Bearer {signed}")]);
    assert_eq!(
        s.gateway.pool.cooling_reason(account_id(&s.gateway).await),
        Some(CoolingReason::Quota)
    );
}

#[tokio::test]
async fn an_unstored_fence_never_allows_an_issuer_exchange() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    s.gateway
        .db
        .execute(
            "CREATE TRIGGER no_fence BEFORE UPDATE OF until ON refresh_claims
         WHEN NEW.until = 9223372036854775807 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            "CREATE FUNCTION refuse_fence() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER no_fence BEFORE UPDATE OF until ON refresh_claims
         FOR EACH ROW WHEN (NEW.until = 9223372036854775807) EXECUTE FUNCTION refuse_fence();",
        )
        .await;
    let before = s.issuer.seen().len();
    assert_eq!(send(&s.gateway, &s.key).await, 502);
    assert_eq!(s.issuer.seen().len(), before);
    assert!(s.upstream.seen().is_empty());
}
