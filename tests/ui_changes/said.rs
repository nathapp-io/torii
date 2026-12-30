//! What the operator is told: that a change was made, all that is wrong with
//! a form, and that a key must be stored.

use serde_json::json;

use crate::operator::*;

type Fields<'a> = Vec<(&'a str, &'a str)>;

#[tokio::test]
async fn every_change_is_confirmed_once() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let first = operator.account("prov", "first").await;
    operator.account("prov", "second").await;
    let key = |route: &str| format!("keys/{id}/{route}");
    let account = |route: &str| format!("accounts/{first}/{route}");
    let all = ("providers", "all");
    let limit = ("day.requests", "5");
    let steps: Vec<(String, Fields, &str)> = vec![
        (
            "new-project".into(),
            vec![("name", "app-two"), all],
            "The project app-two is created.",
        ),
        (
            "projects/app-two/edit".into(),
            vec![("name", "app-three"), all],
            "The project app-three is saved.",
        ),
        (
            "projects/app-three/edit".into(),
            vec![all],
            "Nothing was changed.",
        ),
        (
            "projects/app-three/disable".into(),
            vec![],
            "The project app-three is disabled.",
        ),
        (
            "projects/app-three/enable".into(),
            vec![],
            "The project app-three is enabled.",
        ),
        (
            "projects/app-three/delete".into(),
            vec![],
            "The project app-three is deleted.",
        ),
        (key("edit"), vec![all, limit], "The key one-dev is saved."),
        (key("edit"), vec![all, limit], "Nothing was changed."),
        (key("disable"), vec![], "The key one-dev is disabled."),
        (key("enable"), vec![], "The key one-dev is enabled."),
        (key("delete"), vec![], "The key one-dev is deleted."),
        (account("down"), vec![], "The account first is moved down."),
        (account("down"), vec![], "Nothing was changed."),
        (account("up"), vec![], "The account first is moved up."),
        (account("disable"), vec![], "The account first is disabled."),
        (account("enable"), vec![], "The account first is enabled."),
    ];

    for (action, fields, words) in steps {
        let reply = operator.post(&action, &fields).await;
        let page = operator.led_to(&reply);
        let body = operator.page(&page).await;
        let said = between(&body, "role=\"status\"", "</div>");
        assert!(said.contains(words), "{action}: {said}");
        // It is where the reader is, not at the top of the side list.
        assert!(said.contains("autofocus"), "{action}: {said}");
        let again = operator.page(&page).await;
        assert!(!again.contains(words), "{action}: {again}");
    }
}

#[tokio::test]
async fn an_edit_page_has_one_form_that_saves_everything() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;

    for (action, name) in [
        (format!("keys/{id}/edit"), "label"),
        ("projects/app-one/edit".to_string(), "name"),
    ] {
        let body = operator.page(&action).await;
        assert_eq!(main_of(&body).matches("<form").count(), 1, "{body}");
        let fields = [
            (name, "renamed"),
            ("providers", "only"),
            ("provider", "prov"),
            ("day.requests", "7"),
        ];
        let reply = operator.post(&action, &fields).await;
        operator.led_to(&reply);
    }

    for (what, name) in [("keys", "label"), ("projects", "name")] {
        let made = operator.find(what, name, "renamed").await.unwrap();
        assert_eq!(made["providers"], json!(["prov"]), "{what}");
        assert_eq!(made["limits"], json!(["day:requests=7"]), "{what}");
    }
}

#[tokio::test]
async fn an_edit_with_one_mistake_changes_nothing() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let before = operator.everything().await;

    for (action, name) in [
        (format!("keys/{id}/edit"), "label"),
        ("projects/app-one/edit".to_string(), "name"),
    ] {
        let fields = [(name, "renamed"), ("providers", "all"), ("day.cost", "x")];
        let reply = operator.post(&action, &fields).await;
        assert_eq!(reply.status, 400, "{}", reply.body);
        let field = tag_with(&reply.body, &format!("id=\"{name}\""));
        assert!(field.contains("value=\"renamed\""), "{field}");
        assert!(tag_with(&reply.body, "id=\"day-cost\"").contains("value=\"x\""));
    }

    assert_eq!(operator.everything().await, before);
}

#[tokio::test]
async fn all_that_is_wrong_is_said_at_once_and_by_name() {
    let operator = Operator::open().await;
    let default = "projects/default/new-key";
    let names = [
        ("new-project", "name", "Name must be 1 to 64 characters"),
        (default, "label", "Label must be 1 to 64 characters"),
    ];

    for (action, name, words) in names {
        let fields = [
            (name, "Bad One"),
            ("providers", "all"),
            ("provider", "prov"),
            ("day.requests", "0"),
            ("month.cost", "1,5"),
        ];
        let reply = operator.post(action, &fields).await;
        assert_eq!(reply.status, 400, "{}", reply.body);
        let alert = between(&reply.body, "role=\"alert\"", "</div>");
        for (field, said) in [
            (name, words),
            ("providers", "Ticks count only with"),
            (
                "day-requests",
                "Requests per day must be a number greater than 0.",
            ),
            (
                "month-cost",
                "Cost, USD per month must be a number greater than 0.",
            ),
        ] {
            let link = between(alert, &format!("href=\"#{field}\""), "</a>");
            assert!(link.contains(said), "{field}: {alert}");
        }
        assert!(!alert.contains('`'), "{alert}");
        for id in [name, "day-requests", "month-cost"] {
            let field = tag_with(&reply.body, &format!("id=\"{id}\""));
            assert!(field.contains("aria-invalid=\"true\""), "{field}");
        }
    }
}

#[tokio::test]
async fn a_new_key_is_guarded_until_it_is_stored() {
    let operator = Operator::open().await;
    let fields = [("label", "one-dev"), ("providers", "all")];

    let reply = operator.post("projects/default/new-key", &fields).await;
    let script = operator.ui.get("/assets/app.js", None).await.body;

    // Copying is the first thing to do here.
    let copy = tag_with(&reply.body, "id=\"copy\"");
    assert!(!copy.contains("plain"), "{copy}");
    let stored = tag_with(&reply.body, "id=\"stored\"");
    assert!(stored.contains("class=\"button plain\""), "{stored}");
    assert!(script.contains("beforeunload"), "{script}");
}

#[tokio::test]
async fn what_removes_or_stops_does_not_look_like_what_makes() {
    let operator = Operator::open().await;
    let id = operator.key("default", "one-dev", None).await;

    for route in ["replace", "disable", "delete"] {
        let body = operator.page(&format!("keys/{id}/{route}")).await;
        let button = tag_with(main_of(&body), "<button");
        assert!(button.contains("class=\"danger\""), "{route}: {button}");
    }
    let body = operator.page("new-project").await;
    let button = tag_with(main_of(&body), "<button");
    assert!(!button.contains("danger"), "{button}");
}

#[tokio::test]
async fn a_project_that_is_gone_does_not_hide_another_mistake() {
    let operator = Operator::open().await;
    let id = operator.key("default", "one-dev", None).await;
    let fields = [
        ("project", "999"),
        ("providers", "all"),
        ("provider", "prov"),
    ];

    let reply = operator.post(&format!("keys/{id}/edit"), &fields).await;

    let alert = between(&reply.body, "role=\"alert\"", "</div>");
    assert!(alert.contains("No such project"), "{alert}");
    assert!(alert.contains("Ticks count only with"), "{alert}");
}

#[tokio::test]
async fn limits_that_cannot_be_read_do_not_stop_a_rename() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("default", "one-dev", None).await;
    let broken = "UPDATE projects SET limits = 'broken' WHERE name = 'app-one';
         UPDATE gateway_keys SET limits = 'broken' WHERE label = 'one-dev'";
    operator.ui.gateway.db.execute(broken, broken).await;

    for (action, what, name) in [
        (format!("keys/{id}/edit"), "keys", "label"),
        ("projects/app-one/edit".to_string(), "projects", "name"),
    ] {
        let fields = [(name, "renamed"), ("providers", "all")];
        let reply = operator.post(&action, &fields).await;
        let page = operator.page(&operator.led_to(&reply)).await;
        assert!(page.contains("Its limits cannot be read and were left as they are."));
        let made = operator.find(what, name, "renamed").await.unwrap();
        assert_ne!(made["limits"], json!([]), "{what}");
    }
}
