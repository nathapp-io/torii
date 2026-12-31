//! A key that works until a time: setting it, taking it away and seeing it.

use std::time::Duration;

use serde_json::{Value, json};
use torii::clock::Clock;

use super::common::TestGateway;
use super::support::*;

const DAY: Duration = Duration::from_secs(86_400);

/// The first key as the admin API lists it. The clock starts on 2027-01-15,
/// 08:00 UTC.
async fn listed(gateway: &TestGateway) -> Value {
    let (_, listed) = admin(gateway, "GET", "/keys", "").await;
    serde_json::from_str::<Value>(&listed).unwrap()[0].clone()
}

/// The cells of the only key, by the columns' names.
async fn cells(gateway: &TestGateway) -> (String, String) {
    let list = ok(gateway, &["key", "list"]).await.stdout;
    let mut lines = list.lines();
    let header = lines.next().unwrap();
    let row = lines.next().unwrap();
    let from = |name: &str| {
        header
            .find(name)
            .unwrap_or_else(|| panic!("no {name}: {header}"))
    };
    let (expires, used) = (from("EXPIRES"), from("LAST_USED"));
    let cell = |text: Option<&str>| text.unwrap_or_default().trim().to_string();
    (cell(row.get(expires..used)), cell(row.get(used..)))
}

#[tokio::test]
async fn a_key_is_made_with_an_expiry_in_days_or_on_a_date() {
    for (given, stored) in [
        ("30d", "2027-02-14T08:00:00Z"),
        ("2027-03-01", "2027-03-01T00:00:00Z"),
    ] {
        let (_upstream, gateway) = setup().await;

        ok(&gateway, &["key", "create", "a", "--expires", given]).await;

        let key = listed(&gateway).await;
        assert_eq!(key["expires_at"], stored, "{given}");
        assert_eq!(key["created_at"], "2027-01-15T08:00:00Z");
        assert_eq!(cells(&gateway).await.0, stored);
    }
}

#[tokio::test]
async fn an_expiry_is_changed_and_taken_away_with_the_rest_of_an_edit() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a"]).await;
    assert_eq!(listed(&gateway).await["expires_at"], Value::Null);
    assert_eq!(cells(&gateway).await.0, "-");

    ok(
        &gateway,
        &["key", "edit", "1", "--expires", "1d", "--label", "b"],
    )
    .await;
    let set = listed(&gateway).await;
    assert_eq!(set["expires_at"], "2027-01-16T08:00:00Z");
    assert_eq!(set["label"], "b");
    ok(&gateway, &["key", "edit", "1", "--label", "c"]).await;
    assert_eq!(listed(&gateway).await["expires_at"], set["expires_at"]);
    ok(&gateway, &["key", "edit", "1", "--no-expiry"]).await;

    assert_eq!(listed(&gateway).await["expires_at"], Value::Null);
    let both = ["key", "edit", "1", "--no-expiry", "--expires", "1d"];
    let ran = run_in(gateway.home.path(), &both, b"").await;
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
}

#[tokio::test]
async fn an_expiry_that_is_none_changes_nothing_and_is_not_repeated() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a"]).await;
    for text in [
        "0d",
        "3651d",
        "2027-01-15",
        "2027-02-30",
        "zz-soon",
        "",
        "1.5d",
    ] {
        for args in [
            vec!["key", "create", "b", "--expires", text],
            vec!["key", "edit", "1", "--label", "b", "--expires", text],
        ] {
            let ran = run_in(gateway.home.path(), &args, b"").await;

            assert_eq!(ran.code, Some(1), "{args:?}: {}", ran.stderr);
            assert!(ran.stderr.contains("`expires` must be"), "{}", ran.stderr);
            assert!(!ran.stderr.contains("zz-soon"), "{}", ran.stderr);
        }
    }
    assert_eq!(gateway.store.list_keys().await.unwrap().len(), 1);
    assert_eq!(listed(&gateway).await["label"], "a");
}

#[tokio::test]
async fn an_expired_key_is_listed_as_that_and_a_new_secret_does_not_revive_it() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a", "--expires", "1d"]).await;
    gateway.clock.advance(DAY);
    assert_eq!(cells(&gateway).await.0, "expired 2027-01-16T08:00:00Z");

    let replaced = ok(&gateway, &["key", "replace", "1"]).await;

    let warning = "warning: the key has expired, so it does not work until \
                   `torii key edit <id>` gives it a later --expires or --no-expiry";
    assert!(replaced.stderr.contains(warning), "{}", replaced.stderr);
    assert_eq!(replaced.stdout.lines().count(), 1);
    ok(&gateway, &["key", "disable", "1"]).await;
    let enabled = ok(&gateway, &["key", "enable", "1"]).await;
    assert!(enabled.stderr.contains(warning), "{}", enabled.stderr);
    ok(&gateway, &["key", "edit", "1", "--no-expiry"]).await;
    let enabled = ok(&gateway, &["key", "enable", "1"]).await;
    assert_eq!(enabled.stderr, "");
}

#[tokio::test]
async fn the_last_use_is_that_of_the_last_forwarded_request() {
    let (_upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    let key = ok(&gateway, &["key", "create", "a"]).await.stdout;
    let key = key.trim();
    assert_eq!(listed(&gateway).await["last_used"], Value::Null);
    assert_eq!(cells(&gateway).await.1, "-");

    assert_eq!(proxy(&gateway, key, "prov").await, 200);
    gateway.clock.advance(DAY);
    let first = listed(&gateway).await["last_used"].clone();
    // Stored or still waiting makes no difference.
    assert!(gateway.store.flush(Duration::from_secs(30)).await);
    ok(&gateway, &["key", "disable", "1"]).await;
    assert_eq!(proxy(&gateway, key, "prov").await, 401);

    assert_eq!(first, "2027-01-15T08:00:00Z");
    assert_eq!(listed(&gateway).await["last_used"], first);
    assert_eq!(cells(&gateway).await.1, "2027-01-15T08:00:00Z");
    assert!(gateway.clock.now() > std::time::UNIX_EPOCH);
}

/// Neither side sends what the other, of a version from before, would refuse
/// or miss.
#[tokio::test]
async fn versions_from_before_the_expiry_get_on_with_this_one() {
    let new = torii::admin::NewKey {
        label: "a".to_string(),
        providers: None,
        limits: vec![],
        project: None,
        expires: None,
    };
    let sent = serde_json::to_value(&new).unwrap();
    assert!(sent.get("expires").is_none(), "{sent}");
    let edit: torii::admin::KeyEdit = serde_json::from_value(json!({"label": "b"})).unwrap();
    let sent = serde_json::to_value(&edit).unwrap();
    assert!(sent.get("expires").is_none(), "{sent}");
    assert!(sent.get("no_expiry").is_none(), "{sent}");
    let listed = json!({
        "id": 1, "label": "a", "providers": null, "enabled": true, "limits": [],
        "project": "default", "uncounted": "allow", "stopped_until": null,
    });
    let key: torii::admin::KeyInfo = serde_json::from_value(listed).unwrap();
    assert_eq!((key.expires_at, key.last_used), (None, None));
}
