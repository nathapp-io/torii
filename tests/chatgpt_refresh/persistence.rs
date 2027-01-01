//! Writes refused by the database or superseded by a reset.

use super::*;
use torii::chatgpt::refresh::{Outcome, refresh};

#[tokio::test]
async fn a_failed_release_after_storing_tokens_is_reconciled_after_recovery() {
    release_after_recovery(true).await;
}

#[tokio::test]
async fn a_failed_release_after_a_temporary_failure_is_reconciled_after_recovery() {
    release_after_recovery(false).await;
}

async fn release_after_recovery(renew: bool) {
    let s = setup().await;
    let old = sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    let accounts = s.gateway.store.list_accounts(None).await.unwrap();
    let account = accounts.into_iter().next().unwrap();
    let id = account.id;
    let sealed = s.gateway.store.account_secret(id).await.unwrap();
    let tokens = stored(&s.gateway).await.unwrap();
    s.gateway
        .db
        .execute(
            "CREATE TRIGGER no_release BEFORE DELETE ON refresh_claims
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            "CREATE FUNCTION refuse_release() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER no_release BEFORE DELETE ON refresh_claims
         FOR EACH ROW EXECUTE FUNCTION refuse_release();",
        )
        .await;
    let new = jwt("new");
    s.issuer.enqueue(if renew {
        renewed(&new, "r-new")
    } else {
        reply(503, json!({}))
    });

    assert_eq!(
        refresh(&s.gateway.state, &account, &sealed, tokens).await,
        if renew {
            Outcome::Renewed
        } else {
            Outcome::FailedForNow
        }
    );
    assert!(s.gateway.store.account_state(id).await.unwrap().unwrap().2);
    let expected = if renew { new } else { old };
    assert_eq!(stored(&s.gateway).await.unwrap().access_token, expected);
    assert!(s.upstream.seen().is_empty());

    // The claim's ordinary expiry does not remove a fence. Recovery must
    // retry the holder-conditional release, with no additional sign-in.
    s.gateway.clock.advance(Duration::from_secs(91));
    s.gateway
        .db
        .execute(
            "DROP TRIGGER no_release;",
            "DROP TRIGGER no_release ON refresh_claims;",
        )
        .await;
    let recovered = tokio::time::timeout(Duration::from_secs(5), async {
        while s.gateway.store.account_state(id).await.unwrap().unwrap().2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        recovered.is_ok(),
        "release was not reconciled after database recovery"
    );
    assert_eq!(send(&s.gateway, &s.key).await, 200);
    assert_eq!(bearers(&s.upstream), [format!("Bearer {expected}")]);
    assert_eq!(refreshes(&s.issuer), 1);
}

#[tokio::test]
async fn a_write_the_database_refuses_is_tried_again() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let new = jwt("new");
    let release = s.issuer.enqueue_held(renewed(&new, "r-new"));
    let before = s.issuer.seen().len();
    let sent = tokio::spawn({
        let request = client()
            .post(s.gateway.url(PATH))
            .bearer_auth(&s.key)
            .body("{}");
        async move { request.send().await.unwrap().status().as_u16() }
    });
    until_seen(&s.issuer, before + 1).await;
    let db = &s.gateway.db;
    db.execute(
        "CREATE TRIGGER refuse BEFORE UPDATE OF secret ON accounts
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER refuse BEFORE UPDATE OF secret ON accounts
         FOR EACH ROW EXECUTE FUNCTION refuse();",
    )
    .await;
    release.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    // Refused so far.
    assert_eq!(stored(&s.gateway).await.unwrap().refresh_token, "r-old");
    db.execute("DROP TRIGGER refuse;", "DROP TRIGGER refuse ON accounts;")
        .await;

    assert_eq!(sent.await.unwrap(), 200);
    let tokens = stored(&s.gateway).await.unwrap();
    assert_eq!(tokens.access_token, new);
    assert_eq!(tokens.refresh_token, "r-new");
    assert_eq!(bearers(&s.upstream), [format!("Bearer {new}")]);
}

#[tokio::test]
async fn a_secret_a_master_key_reset_emptied_meanwhile_stays_empty() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let release = s.issuer.enqueue_held(renewed(&jwt("new"), "r-new"));
    let before = s.issuer.seen().len();
    let sent = tokio::spawn({
        let request = client()
            .post(s.gateway.url(PATH))
            .bearer_auth(&s.key)
            .body("{}");
        async move { request.send().await.unwrap().status().as_u16() }
    });
    until_seen(&s.issuer, before + 1).await;

    let judged = s.gateway.store.keep_master_check(b"unused").await.unwrap();
    let other = MasterKey::generate().seal(b"torii master key check");
    let reset = s
        .gateway
        .store
        .reset_master_key(&other, Some(&judged), "reset", |_, _| false);
    reset.await.unwrap();
    release.send(()).unwrap();

    assert_eq!(sent.await.unwrap(), 503);
    assert!(stored(&s.gateway).await.is_none());
    assert!(s.upstream.seen().is_empty());
}

#[tokio::test]
async fn tokens_refused_by_a_changed_master_key_are_never_sent() {
    let s = setup().await;
    sign_in(&s.gateway, &s.issuer, "old", 3600).await;
    s.gateway.clock.advance(EXPIRED);
    let new = jwt("new");
    s.issuer.enqueue(renewed(&new, "r-new"));
    s.gateway
        .db
        .execute(
            "UPDATE meta SET value = 'b3RoZXI=' WHERE name = 'master_check';",
            "UPDATE meta SET value = 'b3RoZXI=' WHERE name = 'master_check';",
        )
        .await;

    // The write was given up: failed for now, on expired tokens.
    assert_eq!(send(&s.gateway, &s.key).await, 502);

    assert_eq!(refreshes(&s.issuer), 1);
    assert!(!bearers(&s.upstream).contains(&format!("Bearer {new}")));
    assert_eq!(stored(&s.gateway).await.unwrap().refresh_token, "r-old");
}
