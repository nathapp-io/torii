//! A form saves what it showed, and not over what has changed since.

use serde_json::{Value, json};
use torii::limits::parse_rule;
use torii::store::{KeyChange, Providers};

use crate::common::ui::Reply;
use crate::operator::*;

const STALE: &str = "This was changed in the meantime. Nothing was changed. Here is how it is now:";

/// What an old page sends: its token and what it said it showed.
struct Old {
    action: String,
    token: String,
    seen: String,
}

impl Old {
    async fn open(operator: &Operator, action: &str, part: &str) -> Old {
        let body = operator.page(action).await;
        Old {
            action: action.to_string(),
            token: token_of(&body),
            seen: seen_of(&body, part),
        }
    }

    async fn send(&self, operator: &Operator, fields: &[(&str, &str)]) -> Reply {
        let mut all = vec![("seen", self.seen.as_str())];
        all.extend_from_slice(fields);
        operator.send(&self.action, &self.token, &all).await
    }
}

/// Refused as out of date, and nothing written.
async fn assert_stale(operator: &Operator, old: &Old, fields: &[(&str, &str)]) -> Reply {
    let before = operator.everything().await;
    let reply = old.send(operator, fields).await;
    assert_eq!(reply.status, 409, "{}: {}", old.action, reply.body);
    let alert = between(&reply.body, "role=\"alert\"", "</div>");
    assert!(alert.contains(STALE), "{alert}");
    assert_eq!(operator.everything().await, before);
    reply
}

async fn set_providers(operator: &Operator, name: &str, providers: &[&str]) {
    let only = providers.iter().map(|id| id.to_string()).collect();
    let store = &operator.ui.gateway.store;
    let edit = store.edit_project(name, None, Some(Providers::Only(only)));
    edit.await.unwrap();
}

#[tokio::test]
async fn an_old_project_form_does_not_give_back_a_provider() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.project_id("app-one").await;
    let action = "projects/app-one/edit";
    let old = Old::open(&operator, action, "details").await;
    set_providers(&operator, "app-one", &["prov"]).await;
    let fields = [
        ("project_id", id.as_str()),
        ("part", "details"),
        ("name", "app-two"),
        ("providers", "all"),
    ];

    let reply = assert_stale(&operator, &old, &fields).await;

    // The form as it is now, not as it was sent.
    assert!(tag_with(&reply.body, "id=\"name\"").contains("value=\"app-one\""));
    assert!(tag_with(&reply.body, "value=\"only\"").contains("checked"));
    assert!(tag_with(&reply.body, "value=\"prov\"").contains("checked"));
    let now = Old {
        action: action.to_string(),
        token: token_of(&reply.body),
        seen: seen_of(&reply.body, "details"),
    };
    let fields = [
        ("project_id", id.as_str()),
        ("part", "details"),
        ("name", "app-two"),
        ("providers", "only"),
        ("provider", "prov"),
    ];
    let reply = now.send(&operator, &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/app-two");
    let made = operator.find("projects", "name", "app-two").await.unwrap();
    assert_eq!(made["providers"], json!(["prov"]));
}

#[tokio::test]
async fn an_old_key_form_does_not_undo_what_changed() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("default", "one-dev", None).await;
    let default = operator.project_id("default").await;
    let other = operator.project_id("app-one").await;
    let action = format!("keys/{id}/edit");
    let fields = [
        ("part", "details"),
        ("label", "mine"),
        ("project", default.as_str()),
        ("providers", "all"),
    ];
    let changes = [
        KeyChange {
            label: Some("theirs".to_string()),
            ..KeyChange::default()
        },
        KeyChange {
            providers: Some(Providers::Only(vec!["prov".to_string()])),
            ..KeyChange::default()
        },
        KeyChange {
            project: Some("app-one".to_string()),
            ..KeyChange::default()
        },
    ];

    for change in changes {
        let old = Old::open(&operator, &action, "details").await;
        let store = &operator.ui.gateway.store;
        store.edit_key(id, change).await.unwrap();

        let reply = assert_stale(&operator, &old, &fields).await;

        assert!(tag_with(&reply.body, "id=\"label\"").contains("value=\"theirs\""));
    }
    let moved = format!("value=\"{other}\"");
    let body = operator.page(&action).await;
    assert!(tag_with(&body, &moved).contains("selected"), "{body}");
}

#[tokio::test]
async fn old_limits_are_not_written_over_new_ones() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let project = operator.project_id("app-one").await;
    let rules = [parse_rule("day:requests=5").unwrap()];
    let fields = [
        ("project_id", project.as_str()),
        ("part", "limits"),
        ("week.requests", "3"),
    ];

    let action = "projects/app-one/edit";
    let old = Old::open(&operator, action, "limits").await;
    let store = &operator.ui.gateway.store;
    store.set_project_limits("app-one", &rules).await.unwrap();
    let reply = assert_stale(&operator, &old, &fields).await;
    assert!(tag_with(&reply.body, "name=\"day.requests\"").contains("value=\"5\""));
    assert!(tag_with(&reply.body, "name=\"week.requests\"").contains("value=\"\""));

    let action = format!("keys/{id}/edit");
    let old = Old::open(&operator, &action, "limits").await;
    store.set_key_limits(id, &rules).await.unwrap();
    let reply = assert_stale(&operator, &old, &fields[1..]).await;
    assert!(tag_with(&reply.body, "name=\"day.requests\"").contains("value=\"5\""));
}

#[tokio::test]
async fn a_list_that_became_unreadable_is_a_change() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let project = operator.project_id("app-one").await;
    let old = Old::open(&operator, "projects/app-one/edit", "details").await;
    let broken = "UPDATE projects SET providers = 'broken' WHERE name = 'app-one'";
    operator.ui.gateway.db.execute(broken, broken).await;
    let fields = [
        ("project_id", project.as_str()),
        ("part", "details"),
        ("name", "app-two"),
        ("providers", "all"),
    ];

    assert_stale(&operator, &old, &fields).await;
}

#[tokio::test]
async fn what_the_form_does_not_show_is_no_change_of_it() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    set_providers(&operator, "app-one", &["prov", "spare"]).await;
    let project = operator.project_id("app-one").await;
    let old = Old::open(&operator, "projects/app-one/edit", "details").await;
    // The same set, limits of the other form, and whether it is enabled.
    set_providers(&operator, "app-one", &["spare", "prov", "spare"]).await;
    let store = &operator.ui.gateway.store;
    let rules = [parse_rule("day:requests=5").unwrap()];
    store.set_project_limits("app-one", &rules).await.unwrap();
    store.set_project_enabled("app-one", false).await.unwrap();
    let fields = [
        ("project_id", project.as_str()),
        ("part", "details"),
        ("name", "app-two"),
        ("providers", "only"),
        ("provider", "prov"),
        ("provider", "spare"),
    ];

    let reply = old.send(&operator, &fields).await;

    assert_eq!(operator.led_to(&reply), "projects/app-two");
}

#[tokio::test]
async fn an_edit_form_that_does_not_say_what_it_showed_is_not_saved() {
    let operator = Operator::open().await;
    let id = operator.key("default", "one-dev", None).await;
    let token = operator.token("").await;
    let fields = [("part", "details"), ("label", "two")];

    let reply = operator
        .send(&format!("keys/{id}/edit"), &token, &fields)
        .await;

    assert_eq!(reply.status, 409, "{}", reply.body);
    assert!(operator.find("keys", "label", "one-dev").await.is_some());
}

#[tokio::test]
async fn a_form_shown_after_a_refusal_can_be_sent_again() {
    let operator = Operator::open().await;
    operator.key("default", "taken", None).await;
    let id = operator.key("default", "one-dev", None).await;
    let default = operator.project_id("default").await;
    let action = format!("keys/{id}/edit");
    let old = Old::open(&operator, &action, "details").await;
    let fields = |label: &'static str| {
        [
            ("part", "details"),
            ("label", label),
            ("project", default.as_str()),
            ("providers", "all"),
        ]
    };

    let reply = old.send(&operator, &fields("taken")).await;
    assert_eq!(reply.status, 409, "{}", reply.body);
    let again = Old {
        action,
        token: token_of(&reply.body),
        seen: seen_of(&reply.body, "details"),
    };
    let reply = again.send(&operator, &fields("two")).await;

    assert_eq!(operator.led_to(&reply), "projects/default");
}

#[tokio::test]
async fn a_key_is_not_given_to_a_project_remade_under_the_same_name() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("default", "one-dev", None).await;
    let chosen = operator.project_id("app-one").await;
    let action = format!("keys/{id}/edit");
    let old = Old::open(&operator, &action, "details").await;
    let store = &operator.ui.gateway.store;
    store.delete_project("app-one").await.unwrap();
    operator.project("app-one").await;
    let fields = [
        ("part", "details"),
        ("label", "one-dev"),
        ("project", chosen.as_str()),
        ("providers", "all"),
    ];

    let reply = old.send(&operator, &fields).await;

    assert_eq!(reply.status, 404, "{}", reply.body);
    let alert = between(&reply.body, "role=\"alert\"", "</div>");
    assert!(alert.contains("no such project"), "{alert}");
    let made: Value = operator.find("keys", "label", "one-dev").await.unwrap();
    assert_eq!(made["project"], "default");
}
