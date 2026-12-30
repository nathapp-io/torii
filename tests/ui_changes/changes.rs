//! Every change the forms make.

use serde_json::json;

use crate::operator::*;

/// The one new line that says what the web UI changed.
fn logged(log: &Captured, seen: &mut usize, what: &str) {
    let changes = log.changes();
    assert_eq!(changes.len(), *seen + 1, "{what}: {changes:?}");
    let line = changes.last().unwrap();
    assert!(line.contains(what) && line.contains("INFO"), "{line}");
    *seen += 1;
}

#[tokio::test]
async fn each_change_works_and_is_logged_once() {
    let (log, _guard) = capture();
    let operator = Operator::open().await;
    let mut seen = 0;

    projects(&operator, &log, &mut seen).await;
    keys(&operator, &log, &mut seen).await;
    accounts(&operator, &log, &mut seen).await;
}

async fn projects(operator: &Operator, log: &Captured, seen: &mut usize) {
    let fields = [
        ("name", " app-one "),
        ("providers", "only"),
        ("provider", "prov"),
        ("day.requests", "1,000"),
    ];
    let reply = operator.post("new-project", &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/app-one");
    let made = operator.find("projects", "name", "app-one").await.unwrap();
    assert_eq!(made["providers"], json!(["prov"]));
    assert_eq!(made["limits"], json!(["day:requests=1000"]));
    logged(log, seen, "project created");

    let fields = [
        ("name", "app-two"),
        ("providers", "all"),
        ("day.requests", "1000"),
    ];
    let reply = operator.post("projects/app-one/edit", &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/app-two");
    let made = operator.find("projects", "name", "app-two").await.unwrap();
    assert_eq!(made["providers"], json!(null));
    logged(log, seen, "project changed");

    let fields = [("providers", "all"), ("week.cost", "2.5")];
    let reply = operator.post("projects/app-two/edit", &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/app-two");
    let made = operator.find("projects", "name", "app-two").await.unwrap();
    assert_eq!(made["limits"], json!(["week:cost=2.5"]));
    logged(log, seen, "project limits set");

    for (action, enabled, line) in [
        ("disable", false, "project disabled"),
        ("enable", true, "project enabled"),
    ] {
        let action = format!("projects/app-two/{action}");
        let reply = operator.post(&action, &[]).await;
        assert_eq!(operator.led_to(&reply), "projects/app-two");
        let made = operator.find("projects", "name", "app-two").await.unwrap();
        assert_eq!(made["enabled"], json!(enabled));
        logged(log, seen, line);
    }

    let reply = operator.post("projects/app-two/delete", &[]).await;
    assert_eq!(operator.led_to(&reply), "");
    assert_eq!(operator.find("projects", "name", "app-two").await, None);
    logged(log, seen, "project deleted");
}

async fn keys(operator: &Operator, log: &Captured, seen: &mut usize) {
    operator.project("app-one").await;
    let fields = [
        ("label", "one-dev "),
        ("providers", "only"),
        ("provider", "prov"),
        ("month.tokens", "5000"),
        ("day.requests", "5"),
    ];
    let reply = operator.post("projects/default/new-key", &fields).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let made = operator.find("keys", "label", "one-dev").await.unwrap();
    assert_eq!(made["project"], "default");
    assert_eq!(made["providers"], json!(["prov"]));
    assert_eq!(
        made["limits"],
        json!(["day:requests=5", "month:tokens=5000"])
    );
    logged(log, seen, "key created");
    let key = format!("keys/{}", made["id"]);

    let app = operator.project_id("app-one").await;
    let fields = [
        ("label", "one-ci"),
        ("project", app.as_str()),
        ("providers", "all"),
        ("month.tokens", "5000"),
        ("day.requests", "5"),
    ];
    let reply = operator.post(&format!("{key}/edit"), &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/app-one");
    let made = operator.find("keys", "label", "one-ci").await.unwrap();
    assert_eq!(made["project"], "app-one");
    assert_eq!(made["providers"], json!(null));
    logged(log, seen, "key changed");

    let fields = [("providers", "all"), ("day.requests", "9")];
    let reply = operator.post(&format!("{key}/edit"), &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/app-one");
    let made = operator.find("keys", "label", "one-ci").await.unwrap();
    assert_eq!(made["limits"], json!(["day:requests=9"]));
    logged(log, seen, "key limits set");

    let reply = operator.post(&format!("{key}/replace"), &[]).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let store = &operator.ui.gateway.store;
    let found = store.find_key(&key_of(&reply.body)).await.unwrap();
    assert_eq!(found.unwrap().key.label, "one-ci");
    logged(log, seen, "key replaced");

    for (action, enabled, line) in [
        ("disable", false, "key disabled"),
        ("enable", true, "key enabled"),
    ] {
        let reply = operator.post(&format!("{key}/{action}"), &[]).await;
        assert_eq!(operator.led_to(&reply), "projects/app-one");
        let made = operator.find("keys", "label", "one-ci").await.unwrap();
        assert_eq!(made["enabled"], json!(enabled));
        logged(log, seen, line);
    }

    let reply = operator.post(&format!("{key}/delete"), &[]).await;
    assert_eq!(operator.led_to(&reply), "projects/app-one");
    assert_eq!(operator.find("keys", "label", "one-ci").await, None);
    logged(log, seen, "key deleted");
}

async fn accounts(operator: &Operator, log: &Captured, seen: &mut usize) {
    let first = operator.account("prov", "first").await;
    let second = operator.account("prov", "second").await;

    for (action, state, line) in [
        ("disable", "disabled", "account disabled"),
        ("enable", "active", "account enabled"),
    ] {
        let reply = operator
            .post(&format!("accounts/{first}/{action}"), &[])
            .await;
        assert_eq!(operator.led_to(&reply), "accounts");
        let made = operator.find("accounts", "name", "first").await.unwrap();
        assert_eq!(made["state"], state);
        logged(log, seen, line);
    }

    for (action, order) in [
        (format!("accounts/{second}/up"), ["second", "first"]),
        (format!("accounts/{second}/down"), ["first", "second"]),
    ] {
        let reply = operator.post(&action, &[]).await;
        assert_eq!(operator.led_to(&reply), "accounts");
        assert_eq!(operator.names().await, order);
        logged(log, seen, "account order set");
    }

    let reply = operator
        .post(&format!("accounts/{first}/delete"), &[])
        .await;
    assert_eq!(operator.led_to(&reply), "accounts");
    assert_eq!(operator.find("accounts", "name", "first").await, None);
    assert_eq!(operator.names().await, ["second"]);
    logged(log, seen, "account deleted");
}

#[tokio::test]
async fn saving_what_is_stored_changes_nothing() {
    let (log, _guard) = capture();
    let operator = Operator::open().await;
    let id = operator
        .key("default", "one-dev", Some(&["prov", "spare"]))
        .await;
    let action = format!("keys/{id}/edit");
    let default = operator.project_id("default").await;

    let details = [
        ("label", " one-dev"),
        ("project", default.as_str()),
        ("providers", "only"),
        ("provider", "spare"),
        ("provider", "prov"),
    ];
    let reply = operator.post(&action, &details).await;
    assert_eq!(operator.led_to(&reply), "projects/default");
    let fields = [("providers", "all")];
    let reply = operator.post("projects/default/edit", &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/default");

    assert_eq!(log.changes(), Vec::<String>::new());
}

#[tokio::test]
async fn a_warning_is_shown_after_the_change() {
    let operator = Operator::open().await;
    let fields = [
        ("name", "app-one"),
        ("providers", "all"),
        ("day.tokens", "10"),
    ];

    let reply = operator.post("new-project", &fields).await;
    let page = operator.led_to(&reply);
    let first = operator.page(&page).await;
    let second = operator.page(&page).await;

    assert!(first.contains("can under-count"), "{first}");
    assert!(first.contains("role=\"status\""), "{first}");
    assert!(!second.contains("can under-count"), "{second}");
}
