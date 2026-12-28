//! A change is made to what the page showed, and to nothing else.

use serde_json::{Value, json};

use crate::operator::*;

const GONE: &str = "This project no longer exists.";
const CHANGED: &str = "This project was changed in the meantime. Nothing was changed.";

type Fields = &'static [(&'static str, &'static str)];

/// The forms and questions about one project: the page each is on, where it is
/// sent and what is filled in.
const PROJECT_FORMS: [(&str, &str, Fields); 6] = [
    (
        "projects/app-one/new-key",
        "projects/app-one/new-key",
        &[("label", "two"), ("providers", "all")],
    ),
    (
        "projects/app-one/edit",
        "projects/app-one/edit",
        &[
            ("part", "details"),
            ("name", "app-two"),
            ("providers", "all"),
        ],
    ),
    (
        "projects/app-one/edit",
        "projects/app-one/edit",
        &[("part", "limits"), ("day.requests", "3")],
    ),
    ("projects/app-one/disable", "projects/app-one/disable", &[]),
    ("projects/app-one/delete", "projects/app-one/delete", &[]),
    ("projects/app-one", "projects/app-one/enable", &[]),
];

/// What the hidden fields of the form for `action` on `page` hold: its token
/// and the project it was made for.
async fn held(operator: &Operator, page: &str, action: &str) -> (String, String) {
    let body = operator.page(page).await;
    let target = format!("action=\"{}{action}\"", operator.session.path);
    let form = between(&body, &target, "</form>");
    let tag = tag_with(form, "name=\"project_id\"");
    let id = tag
        .split("value=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    (token_of(form), id.to_string())
}

#[tokio::test]
async fn a_form_for_a_project_that_was_remade_or_deleted_changes_nothing() {
    for (page, action, fields) in PROJECT_FORMS {
        let operator = Operator::open().await;
        operator.project("app-one").await;
        let store = &operator.ui.gateway.store;
        // So that the page offers to enable it.
        store.set_project_enabled("app-one", false).await.unwrap();
        let first = held(&operator, page, action).await;
        let second = held(&operator, page, action).await;
        store.delete_project("app-one").await.unwrap();
        operator.project("app-one").await;
        let before = operator.everything().await;

        let mut all = vec![("project_id", first.1.as_str())];
        all.extend_from_slice(fields);
        let reply = operator.send(action, &first.0, &all).await;

        assert_eq!(reply.status, 409, "{action}: {}", reply.body);
        assert!(reply.body.contains(CHANGED), "{action}: {}", reply.body);
        assert_eq!(operator.everything().await, before, "{action}");

        store.delete_project("app-one").await.unwrap();
        let mut all = vec![("project_id", second.1.as_str())];
        all.extend_from_slice(fields);
        let reply = operator.send(action, &second.0, &all).await;
        assert_eq!(reply.status, 404, "{action}: {}", reply.body);
        assert!(reply.body.contains(GONE), "{action}: {}", reply.body);
    }
}

#[tokio::test]
async fn a_project_form_that_names_no_project_changes_nothing() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let before = operator.everything().await;
    let token = operator.token("").await;

    let reply = operator.send("projects/app-one/delete", &token, &[]).await;

    assert_eq!(reply.status, 409, "{}", reply.body);
    assert_eq!(operator.everything().await, before);
}

#[tokio::test]
async fn a_form_for_a_key_that_was_deleted_changes_nothing() {
    let operator = Operator::open().await;
    let id = operator.key("default", "one-dev", None).await;
    let details: &[(&str, &str)] = &[("part", "details"), ("label", "two")];
    let limits: &[(&str, &str)] = &[("part", "limits"), ("day.requests", "3")];
    let forms = [
        ("edit", "edit", details),
        ("edit", "edit", limits),
        ("replace", "replace", &[]),
        ("disable", "disable", &[]),
        ("delete", "delete", &[]),
    ];
    let mut shown = Vec::new();
    for (page, action, fields) in forms {
        let token = operator.token(&format!("keys/{id}/{page}")).await;
        shown.push((format!("keys/{id}/{action}"), token, fields));
    }
    operator.ui.gateway.store.delete_key(id).await.unwrap();
    let before = operator.everything().await;

    for (action, token, fields) in shown {
        let reply = operator.send(&action, &token, fields).await;
        assert_eq!(reply.status, 404, "{action}: {}", reply.body);
        assert!(reply.body.contains("This key no longer exists."));
    }
    assert_eq!(operator.everything().await, before);
}

#[tokio::test]
async fn a_provider_listed_twice_is_not_a_change_of_the_list() {
    let operator = Operator::open().await;
    let id = operator
        .key("default", "one-dev", Some(&["gone", "gone"]))
        .await;
    let fields = [
        ("part", "details"),
        ("label", "one-old"),
        ("providers", "only"),
        ("provider", "gone"),
    ];

    let reply = operator.post(&format!("keys/{id}/edit"), &fields).await;

    assert_eq!(operator.led_to(&reply), "projects/default");
    let made = operator.find("keys", "label", "one-old").await.unwrap();
    assert_eq!(made["providers"], json!(["gone", "gone"]));
}

#[tokio::test]
async fn a_key_is_never_moved_to_a_project_nobody_chose() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("default", "one-dev", None).await;
    let action = format!("keys/{id}/edit");
    let body = operator.page(&action).await;
    let (token, seen) = (token_of(&body), seen_of(&body, "details"));
    let app = operator.project_id("app-one").await;
    let store = &operator.ui.gateway.store;
    store.delete_project("app-one").await.unwrap();
    let fields = [
        ("seen", seen.as_str()),
        ("part", "details"),
        ("label", "one-dev"),
        ("project", app.as_str()),
        ("providers", "all"),
    ];

    let reply = operator.send(&action, &token, &fields).await;

    assert_eq!(reply.status, 404, "{}", reply.body);
    let select = between(&reply.body, "<select", "</select>");
    let empty = "<option value=\"\" selected>Choose a project</option>";
    assert!(select.contains(empty), "{select}");
    assert_eq!(select.matches("selected").count(), 1, "{select}");
    assert!(tag_with(select, "name=\"project\"").contains("required"));
    let made = operator.find("keys", "label", "one-dev").await.unwrap();
    assert_eq!(made["project"], "default");

    // A key whose project is listed has no such choice.
    let body = operator.page(&action).await;
    assert!(!body.contains("Choose a project"), "{body}");
}

#[tokio::test]
async fn unreadable_limits_are_removed_only_when_asked_for() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let broken = "UPDATE projects SET limits = 'broken' WHERE name = 'app-one';
         UPDATE gateway_keys SET limits = 'broken' WHERE label = 'one-dev'";
    operator.ui.gateway.db.execute(broken, broken).await;
    let pages = [
        ("projects/app-one/edit".to_string(), "projects", "app-one"),
        (format!("keys/{id}/edit"), "keys", "one-dev"),
    ];

    for (page, what, name) in pages {
        let field = if what == "keys" { "label" } else { "name" };
        let limits = async || operator.find(what, field, name).await.unwrap()["limits"].clone();
        let unreadable = limits().await;
        let body = operator.page(&page).await;
        assert!(body.contains("Remove all limits"), "{body}");

        let reply = operator.post(&page, &[("part", "limits")]).await;
        assert_eq!(reply.status, 400, "{}", reply.body);
        let alert = between(&reply.body, "role=\"alert\"", "</div>");
        assert!(alert.contains("Remove all limits"), "{alert}");
        // Ticked, but with a limit that would be dropped with the rest.
        let fields = [("part", "limits"), ("remove", "all"), ("day.requests", "3")];
        let reply = operator.post(&page, &fields).await;
        assert_eq!(reply.status, 400, "{}", reply.body);
        assert_eq!(limits().await, unreadable);

        let fields = [("part", "limits"), ("remove", "all")];
        let reply = operator.post(&page, &fields).await;
        operator.led_to(&reply);
        assert_eq!(limits().await, Value::Array(Vec::new()));
        let body = operator.page(&page).await;
        assert!(!body.contains("Remove all limits"), "{body}");
    }
}

#[tokio::test]
async fn saving_large_and_fractional_limits_unchanged_writes_nothing() {
    let (log, _guard) = capture();
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let typed = [
        ("part", "limits"),
        ("day.tokens", "9007199254740993"),
        ("day.cost", "0.1"),
        ("week.cost", "1234567.891"),
        ("month.cost", "0.000001"),
        ("month.requests", "1,000,000,000"),
    ];

    for page in [
        "projects/app-one/edit".to_string(),
        format!("keys/{id}/edit"),
    ] {
        let reply = operator.post(&page, &typed).await;
        operator.led_to(&reply);
        let before = log.changes().len();
        // As a browser sends the grid the page shows.
        let body = operator.page(&page).await;
        let shown: Vec<(&str, String)> = typed[1..]
            .iter()
            .map(|(name, _)| {
                let tag = tag_with(&body, &format!("name=\"{name}\""));
                let value = tag.split("value=\"").nth(1).unwrap();
                (*name, value.split('"').next().unwrap().to_string())
            })
            .collect();
        assert!(
            shown.iter().all(|(_, value)| !value.is_empty()),
            "{shown:?}"
        );
        let mut fields = vec![("part", "limits")];
        fields.extend(shown.iter().map(|(name, value)| (*name, value.as_str())));

        let reply = operator.post(&page, &fields).await;

        operator.led_to(&reply);
        assert_eq!(log.changes().len(), before, "{page}: {fields:?}");
    }
}

#[tokio::test]
async fn an_account_whose_secret_is_unreadable_says_what_to_do() {
    let operator = Operator::open().await;
    let db = &operator.ui.gateway.db;
    db.add_account("prov", "broken", b"not sealed by this key")
        .await;
    let account = operator.find("accounts", "name", "broken").await.unwrap();
    assert_eq!(account["state"], "unreadable");
    let id = account["id"].as_i64().unwrap();
    let enable = format!("accounts/{id}/enable");
    let todo = format!("<code>torii account replace {id}</code>");

    let body = operator.page("accounts").await;
    assert!(body.contains(&todo), "{body}");
    assert!(!body.contains(&enable), "{body}");

    // Disabled, it can still be enabled.
    let reply = operator.post(&format!("accounts/{id}/disable"), &[]).await;
    operator.led_to(&reply);
    let body = operator.page("accounts").await;
    assert!(body.contains(&enable), "{body}");
}

#[tokio::test]
async fn a_second_form_is_said_to_be_saved_separately() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;

    for page in [
        "projects/app-one/edit".to_string(),
        format!("keys/{id}/edit"),
    ] {
        let body = operator.page(&page).await;
        let words = "saved separately";
        assert_eq!(body.matches(words).count(), 1, "{page}: {body}");
        let second = body.rfind("<form class=\"stack\"").unwrap();
        assert!(body.find(words).unwrap() > second, "{page}: {body}");
    }
    let fields = [("label", "two"), ("providers", "all")];
    let reply = operator.post("projects/app-one/new-key", &fields).await;
    assert_eq!(reply.body.matches("Store this key now</h1>").count(), 1);
    assert!(
        !reply.body.contains("Store this key now."),
        "{}",
        reply.body
    );
    assert!(reply.body.contains(">torii cannot show it again.</p>"));
}
