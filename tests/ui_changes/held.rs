//! A change is made to what the page showed, and to nothing else.

use serde_json::{Value, json};

use crate::operator::*;
use torii::sealer::Owner;
use torii::store::AccountKind;

const GONE: &str = "This project no longer exists.";
const CHANGED: &str = "This project was changed in the meantime. Nothing was changed.";

type Fields = &'static [(&'static str, &'static str)];

/// The forms and questions about one project: the page each is on, where it is
/// sent and what is filled in.
const PROJECT_FORMS: [(&str, &str, Fields); 5] = [
    (
        "projects/app-one/new-key",
        "projects/app-one/new-key",
        &[("label", "two"), ("providers", "all")],
    ),
    (
        "projects/app-one/edit",
        "projects/app-one/edit",
        &[("name", "app-two"), ("providers", "all")],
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
    let details: &[(&str, &str)] = &[("label", "two")];
    let forms = [
        ("edit", "edit", details),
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
    let (token, seen) = (token_of(&body), seen_of(&body));
    let app = operator.project_id("app-one").await;
    let store = &operator.ui.gateway.store;
    store.delete_project("app-one").await.unwrap();
    let fields = [
        ("seen", seen.as_str()),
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

        let reply = operator.post(&page, &[("providers", "all")]).await;
        assert_eq!(reply.status, 400, "{}", reply.body);
        let alert = between(&reply.body, "role=\"alert\"", "</div>");
        assert!(alert.contains("Remove all limits"), "{alert}");
        // Ticked, but with a limit that would be dropped with the rest.
        let fields = [
            ("providers", "all"),
            ("remove", "all"),
            ("day.requests", "3"),
        ];
        let reply = operator.post(&page, &fields).await;
        assert_eq!(reply.status, 400, "{}", reply.body);
        assert_eq!(limits().await, unreadable);

        let fields = [("providers", "all"), ("remove", "all")];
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
        ("providers", "all"),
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
        let mut fields = vec![("providers", "all")];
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

/// Enabling it would not make its sign-in good.
#[tokio::test]
async fn a_stuck_account_says_to_sign_in_again_and_cannot_be_enabled() {
    let operator = Operator::open().await;
    let store = &operator.ui.gateway.store;
    let check = operator.ui.gateway.state.master_check.as_deref();
    let owner = Owner {
        kind: AccountKind::ChatGpt,
        provider: "openai-codex",
        name: "mine",
    };
    let sealed = operator.ui.gateway.state.master.seal(owner, b"{}");
    let signed = store
        .sign_in_account("openai-codex", "mine", &sealed, check)
        .await;
    let id = signed.unwrap().id;
    assert!(store.claim_refresh(id, "gone", 1, 2).await.unwrap());
    assert!(store.fence_refresh(id, "gone", &sealed, 1).await.unwrap());

    let body = operator.page("accounts").await;

    let todo = "<code>torii account login openai-codex mine</code>";
    assert!(body.contains("Stuck: ") && body.contains(todo), "{body}");
    assert!(!body.contains(&format!("accounts/{id}/enable")), "{body}");
}

#[tokio::test]
async fn the_page_of_a_new_key_says_once_to_store_it() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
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

#[tokio::test]
async fn regression_failed_limits_do_not_commit_a_rename() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    operator.ui.gateway.db.execute(
        "CREATE TRIGGER fail_limits BEFORE UPDATE OF limits ON projects BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
        "ALTER TABLE projects ADD CONSTRAINT no_limits CHECK (limits IS NULL)"
    ).await;
    let reply = operator
        .post(
            "projects/app-one/edit",
            &[
                ("name", "renamed"),
                ("providers", "all"),
                ("day.requests", "10"),
            ],
        )
        .await;
    assert!(reply.status >= 400);
    assert!(operator.find("projects", "name", "app-one").await.is_some());
    assert!(operator.find("projects", "name", "renamed").await.is_none());
}

#[tokio::test]
async fn failed_key_limits_leave_the_entire_key_in_its_original_project() {
    check_failed_save(
        "CREATE TRIGGER fail_limits BEFORE UPDATE OF limits ON gateway_keys
         BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
        "ALTER TABLE gateway_keys ADD CONSTRAINT no_limits CHECK (limits IS NULL)",
        500,
    )
    .await;
}

#[tokio::test]
async fn a_skipped_limit_update_rolls_back_the_move() {
    check_failed_save(
        "CREATE TRIGGER skip_limits BEFORE UPDATE OF limits ON gateway_keys
         BEGIN SELECT RAISE(IGNORE); END;",
        "CREATE FUNCTION skip_limits() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RETURN NULL; END $$;
         CREATE TRIGGER skip_limits BEFORE UPDATE OF limits ON gateway_keys
         FOR EACH ROW EXECUTE FUNCTION skip_limits();",
        409,
    )
    .await;
}

async fn check_failed_save(sqlite: &str, postgres: &str, status: u16) {
    let operator = Operator::open().await;
    operator.project("destination").await;
    let destination = operator.project_id("destination").await;
    let id = operator.key("default", "original", None).await;
    let before = operator.everything().await;
    operator.ui.gateway.db.execute(sqlite, postgres).await;
    let reply = operator
        .post(
            &format!("keys/{id}/edit"),
            &[
                ("label", "renamed"),
                ("project", &destination),
                ("providers", "only"),
                ("provider", "prov"),
                ("day.requests", "5"),
            ],
        )
        .await;
    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(operator.everything().await, before);
}
