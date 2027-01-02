//! Accounts and providers that do not work, and that work again.

use std::time::Duration;

use torii::clock::Clock;
use torii::pool::Outcome;
use torii::sealer::Owner;
use torii::store::AccountKind;

use super::told::Told;
use super::{HOUR, MINUTE};

#[tokio::test]
async fn a_provider_without_a_ready_account_is_told_after_two_minutes() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "sk-marker").await;
    assert!(told.texts().await.is_empty());
    told.rest(1, HOUR);
    assert!(told.texts().await.is_empty());
    assert!(told.over(1).await.is_empty());

    told.gateway.clock.advance(MINUTE);
    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    let alert = &first[0];
    assert_eq!(alert["event"], "provider_not_ready");
    assert_eq!(alert["provider"], "prov");
    assert_eq!(alert["time"], "2027-01-15T08:02:00Z");
    let text = "Provider prov has no working account, so its requests may fail. Account main: \
                Resting until 09:00 UTC, out of quota.";
    assert_eq!(alert["text"], text);
    assert!(!alert.to_string().contains("sk-marker"));
    // The account alone is no news beside its provider.
    assert!(told.over(20).await.is_empty());

    // The rest runs out, which proves nothing.
    assert!(told.over(60).await.is_empty());
    told.serve(1);
    assert_eq!(told.texts().await, ["Provider prov works again."]);
    assert!(told.over(5).await.is_empty());
}

#[tokio::test]
async fn an_account_beside_a_ready_one_is_told_when_it_rests_for_long() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "one", "sk-one").await;
    told.gateway.account("prov", "two", "sk-two").await;
    told.rest(1, 5 * MINUTE);
    assert!(told.over(9).await.is_empty());
    told.serve(1);
    assert!(told.texts().await.is_empty());

    told.rest(1, HOUR);
    let said = told.over(12).await;

    let text = "Account one of prov is not working. Resting until 09:09 UTC, out of quota.";
    assert_eq!(said, [text]);
    told.serve(1);
    assert_eq!(told.texts().await, ["Account one of prov works again."]);
}

#[tokio::test]
async fn an_account_that_torii_disabled_is_told_at_once_and_one_of_the_operator_never() {
    let mut told = Told::new().await;
    for name in ["ended", "wanted-off"] {
        told.gateway.account("prov", name, "secret").await;
    }
    told.gateway.account("spare", "only", "secret").await;
    let store = told.gateway.store.clone();
    for (id, reason) in [
        (1, "the sign-in has ended; run `torii account login`"),
        (2, "disabled by operator"),
        (3, "disabled by operator"),
    ] {
        let set = store.set_account_enabled(id, false, Some(reason)).await;
        assert!(set.unwrap());
    }

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "account_not_ready");
    assert_eq!(first[0]["account"], "ended");
    let text = "Account ended of prov is not working. Disabled: the sign-in has ended; run `torii \
                account login`.";
    assert_eq!(first[0]["text"], text);
    // Its provider has no other that is wanted, which this has said.
    assert!(told.over(20).await.is_empty());
    store.set_account_enabled(1, true, None).await.unwrap();
    told.gateway.pool.clear(1);
    assert_eq!(told.texts().await, ["Account ended of prov works again."]);
}

#[tokio::test]
async fn an_account_that_rested_is_told_again_when_it_is_disabled() {
    let mut told = Told::new().await;
    for name in ["one", "two"] {
        told.gateway.account("prov", name, "secret").await;
    }
    told.rest(1, HOUR);
    assert_eq!(told.over(12).await.len(), 1);

    let store = told.gateway.store.clone();
    let ended = store.set_account_enabled(1, false, Some("the sign-in has ended"));
    ended.await.unwrap();

    let text = "Account one of prov is not working. Disabled: the sign-in has ended.";
    assert_eq!(told.over(3).await, [text]);
}

#[tokio::test]
async fn a_provider_that_fails_every_request_is_told_however_few_there_are() {
    for outcome in [Outcome::Transient, Outcome::AuthRejected] {
        let mut told = Told::new().await;
        told.gateway.account("prov", "main", "secret").await;
        let pool = told.gateway.pool.clone();
        let fail = || pool.report(pool.taken(1), &outcome).unwrap();
        fail();
        assert!(told.over(5).await.is_empty(), "{outcome:?}");
        fail();
        assert!(told.over(5).await.is_empty(), "{outcome:?}");
        fail();

        let said = told.over(5).await;

        assert_eq!(said.len(), 1, "{outcome:?}: {said:?}");
        let text = "Provider prov has no working account, so its requests may fail. Account main: ";
        assert!(said[0].starts_with(text), "{said:?}");
        assert!(told.over(30).await.is_empty(), "{outcome:?}");
        told.serve(1);
        assert_eq!(told.texts().await, ["Provider prov works again."]);
    }
}

/// A job that gives up after a burst, or that runs once a day.
#[tokio::test]
async fn it_does_not_matter_how_the_failures_are_spread() {
    for apart in [Duration::ZERO, 24 * HOUR] {
        let mut told = Told::new().await;
        told.gateway.account("prov", "main", "secret").await;
        let pool = told.gateway.pool.clone();
        for _ in 0..3 {
            assert!(told.texts().await.is_empty(), "{apart:?}");
            told.gateway.clock.advance(apart);
            pool.report(pool.taken(1), &Outcome::AuthRejected).unwrap();
        }

        let said = told.over(3).await;

        let text = "Provider prov has no working account, so its requests may fail. Account \
                    main: 3 requests failed since its last good answer.";
        assert_eq!(said, [text], "{apart:?}");
    }
}

#[tokio::test]
async fn failures_with_a_good_answer_between_are_not_told() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "secret").await;
    let pool = told.gateway.pool.clone();
    for _ in 0..4 {
        for _ in 0..2 {
            pool.report(pool.taken(1), &Outcome::Transient).unwrap();
            assert!(told.over(4).await.is_empty());
        }
        told.serve(1);
    }
}

#[tokio::test]
async fn an_account_that_fails_beside_a_good_one_is_told() {
    let mut told = Told::new().await;
    for name in ["one", "two"] {
        told.gateway.account("prov", name, "secret").await;
    }
    let pool = told.gateway.pool.clone();
    let mut said = Vec::new();
    for _ in 0..4 {
        pool.report(pool.taken(1), &Outcome::AuthRejected).unwrap();
        said.extend(told.over(4).await);
    }

    let text = "Account one of prov is not working. 3 requests failed since its last good answer.";
    assert_eq!(said, [text]);
}

#[tokio::test]
async fn an_account_that_is_deleted_or_disabled_does_not_work_again() {
    let mut told = Told::new().await;
    for name in ["one", "two", "three"] {
        told.gateway.account("prov", name, "secret").await;
    }
    told.rest(1, HOUR);
    told.rest(2, HOUR);
    assert_eq!(told.over(12).await.len(), 2);

    let store = told.gateway.store.clone();
    store.delete_account(1).await.unwrap();
    let off = store.set_account_enabled(2, false, Some("disabled by operator"));
    off.await.unwrap();

    assert!(told.over(90).await.is_empty());
}

#[tokio::test]
async fn a_key_refused_with_403_is_told() {
    let mut told = Told::new().await;
    for name in ["one", "two"] {
        told.gateway.account("prov", name, "secret").await;
    }
    let pool = told.gateway.pool.clone();
    for _ in 0..2 {
        pool.key_refused(pool.taken(1), false, 1);
        assert!(told.over(5).await.is_empty());
    }

    pool.key_refused(pool.taken(1), false, 1);
    pool.rest_refused(pool.taken(1));

    let text = "Account one of prov is not working. Resting until 08:15 UTC, the provider refused \
                its key.";
    assert_eq!(told.texts().await, [text]);
    assert!(told.over(4).await.is_empty());
    told.serve(1);
    assert_eq!(told.texts().await, ["Account one of prov works again."]);
}

/// No request reaches the provider, so no failed one tells of it.
#[tokio::test]
async fn a_sign_in_whose_refresh_never_ended_is_told() {
    let more = "[providers.codex]\nbase_url = \"http://127.0.0.1:1\"\nauth = \"chatgpt\"";
    let mut told = Told::by("cat >> \"$0\"; echo >> \"$0\"", more).await;
    let state = told.gateway.state.clone();
    let owner = Owner {
        kind: AccountKind::ChatGpt,
        provider: "codex",
        name: "one",
    };
    let sealed = state.master.seal(owner, b"{}");
    let check = state.master_check.as_deref();
    let store = &state.store;
    let signed = store.sign_in_account("codex", "one", &sealed, check).await;
    let id = signed.unwrap().id;
    assert!(store.claim_refresh(id, "gone", 1, 2).await.unwrap());
    assert!(store.fence_refresh(id, "gone", &sealed, 1).await.unwrap());

    // One of another instance may be under way.
    assert!(told.over(1).await.is_empty());
    let said = told.over(2).await;

    assert_eq!(said.len(), 1, "{said:?}");
    let start =
        "Provider codex has no working account, so its requests may fail. Account one: Stuck";
    assert!(said[0].starts_with(start), "{said:?}");
    assert!(said[0].contains("torii account login"), "{said:?}");
    store.release_refresh(id, "gone").await.unwrap();
    assert_eq!(told.over(1).await, ["Provider codex works again."]);
}

#[tokio::test]
async fn a_full_account_is_no_problem_until_its_requests_fail() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "one", "sk-one").await;
    told.gateway.account("prov", "two", "sk-two").await;
    told.serve(1);
    told.serve(2);
    let pool = told.gateway.pool.clone();
    let source = told.gateway.state.config.providers["prov"].quota_source();
    let now = told.gateway.clock.now();
    let full = torii::quota::Limit {
        name: "week".to_string(),
        percent: 100.0,
        resets: Some(now + 4 * HOUR),
        seen: now,
    };
    // Each is told of once, for its limit. Neither for not working: it is only
    // tried last, and may still answer.
    pool.note_quota(pool.taken(1), source, vec![full.clone()]);
    pool.note_quota(pool.taken(2), source, vec![full]);
    let said = told.over(30).await;
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said.iter()
            .all(|text| text.contains("100% of its week limit")),
        "{said:?}"
    );

    // Refused for its quota, it rests, and that is told as ever.
    told.rest(1, HOUR);
    told.rest(2, HOUR);
    let said = told.over(3).await;
    let none = "Provider prov has no working account, so its requests may fail.";
    assert!(said.iter().any(|text| text.starts_with(none)), "{said:?}");
    told.serve(1);
    assert_eq!(told.texts().await, ["Provider prov works again."]);
}
