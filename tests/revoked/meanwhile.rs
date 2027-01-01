//! What the operator or the caller does while a key is being checked.

use super::*;

#[tokio::test]
async fn an_account_that_the_operator_disables_keeps_that_reason() {
    let s = setup(ON, &["one", "two"]).await;
    let check = s.until_the_third_check().await;
    s.admin("POST", "/accounts/1/disable", "").await;

    check.send(()).unwrap();

    s.refused(1, 3).await;
    a_moment().await;
    let reason = s.account(1).await.disabled_reason;
    assert_eq!(reason.as_deref(), Some("disabled by operator"));
}

#[tokio::test]
async fn a_check_counts_for_nothing_once_the_setting_is_off() {
    let s = setup(ON, &["one", "two"]).await;
    let check = s.until_the_third_check().await;
    let config = s.gateway.home.path().join("config.toml");
    let off = ON.replace("disable_revoked = true", "disable_revoked = false");
    std::fs::write(config, toml(s.upstream.addr, &off)).unwrap();
    s.gateway.gateway.reload().await.unwrap();

    check.send(()).unwrap();

    a_moment().await;
    assert!(s.account(1).await.enabled);
    assert_eq!(s.gateway.pool.doubt(1).unwrap().refused, 2);
}

#[tokio::test]
async fn a_caller_that_leaves_does_not_prevent_the_check() {
    let s = setup(ON, &["one", "two"]).await;
    s.answer(&[401]);
    let _never = s.upstream.enqueue_held(Canned::new(200, &[], vec![]));
    s.answer(&[401]);
    let request = reqwest::Client::new()
        .post(s.gateway.url("/p/prov/messages"))
        .header("x-api-key", &s.key)
        .body("{}");
    let caller = tokio::spawn(request.send());
    s.seen(2).await;

    caller.abort();

    s.refused(1, 1).await;
}

/// As when the operator enables it through another instance, which cannot tell
/// this one.
#[tokio::test]
async fn an_account_enabled_elsewhere_starts_anew() {
    let s = setup(ON, &["one", "two"]).await;
    let check = s.until_the_third_check().await;
    check.send(()).unwrap();
    s.disabled(1).await;
    let store = &s.gateway.store;
    assert!(store.set_account_enabled(1, true, None).await.unwrap());
    s.gateway.clock.advance(seconds(3600));

    s.bad_round(1).await;

    a_moment().await;
    assert!(s.account(1).await.enabled);
}
