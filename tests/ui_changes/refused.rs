//! What is not done: looking only, forms from elsewhere, what is gone, and
//! what the command line refuses too.

use serde_json::{Value, json};

use crate::operator::*;

/// Every route that changes something, and whether looking at it is a page.
async fn routes(operator: &Operator) -> Vec<(String, bool)> {
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let first = operator.account("prov", "first").await;
    let second = operator.account("prov", "second").await;
    let asked = |route: String| (route, true);
    let only = |route: String| (route, false);
    vec![
        asked("new-project".to_string()),
        asked("projects/app-one/edit".to_string()),
        asked("projects/app-one/disable".to_string()),
        asked("projects/app-one/delete".to_string()),
        only("projects/app-one/enable".to_string()),
        asked("projects/app-one/new-key".to_string()),
        asked(format!("keys/{id}/edit")),
        asked(format!("keys/{id}/replace")),
        asked(format!("keys/{id}/disable")),
        asked(format!("keys/{id}/delete")),
        only(format!("keys/{id}/enable")),
        asked(format!("accounts/{first}/disable")),
        only(format!("accounts/{first}/enable")),
        only(format!("accounts/{second}/up")),
        only(format!("accounts/{first}/down")),
    ]
}

#[tokio::test]
async fn get_changes_nothing() {
    let operator = Operator::open().await;
    let routes = routes(&operator).await;
    let before = operator.everything().await;

    for (route, page) in routes {
        let reply = operator.get(&route).await;
        let expected = if page { 200 } else { 405 };
        assert_eq!(reply.status, expected, "{route}: {}", reply.body);
    }

    assert_eq!(operator.everything().await, before);
}

#[tokio::test]
async fn a_change_without_a_token_or_origin_is_refused() {
    let operator = Operator::open().await;
    let routes = routes(&operator).await;
    let before = operator.everything().await;
    let (ui, session) = (&operator.ui, &operator.session);
    let host = ui.host();
    let body = "name=app-two&label=two&providers=all&part=limits";

    for (route, _) in routes {
        let target = format!("{}{route}", session.path);
        let reply = ui.post(&target, Some(&session.cookie), body).await;
        assert_eq!(reply.status, 409, "{route}: {}", reply.body);

        let token = operator.token("").await;
        let headers = [
            ("host", host.as_str()),
            ("cookie", session.cookie.as_str()),
            ("content-type", "application/x-www-form-urlencoded"),
        ];
        let body = format!("token={token}&{body}");
        let reply = ui.send("POST", &target, &headers, &body).await;
        assert_eq!(reply.status, 403, "{route}: {}", reply.body);

        let reply = ui.post(&target, None, &body).await;
        assert_eq!(reply.status, 401, "{route}: {}", reply.body);
    }

    assert_eq!(operator.everything().await, before);
}

/// A form and the request of the admin API that asks the same.
struct Case {
    form: (&'static str, &'static [(&'static str, &'static str)]),
    api: (&'static str, &'static str, Value),
    status: u16,
}

fn case(
    action: &'static str,
    fields: &'static [(&'static str, &'static str)],
    api: (&'static str, &'static str, Value),
    status: u16,
) -> Case {
    Case {
        form: (action, fields),
        api,
        status,
    }
}

fn cases() -> Vec<Case> {
    vec![
        case(
            "projects/default/new-key",
            &[("label", "Bad Label!"), ("providers", "all")],
            ("POST", "/keys", json!({"label": "Bad Label!"})),
            400,
        ),
        case(
            "projects/default/new-key",
            &[("label", "taken"), ("providers", "all")],
            ("POST", "/keys", json!({"label": "taken"})),
            409,
        ),
        case(
            "projects/default/new-key",
            &[
                ("label", "two"),
                ("providers", "only"),
                ("provider", "gone"),
            ],
            (
                "POST",
                "/keys",
                json!({"label": "two", "providers": ["gone"]}),
            ),
            400,
        ),
        case(
            "new-project",
            &[
                ("name", "app-two"),
                ("providers", "all"),
                ("day.requests", "0"),
            ],
            (
                "POST",
                "/projects",
                json!({"name": "app-two", "limits": ["day:requests=0"]}),
            ),
            400,
        ),
        case(
            "new-project",
            &[("name", "app-one"), ("providers", "all")],
            ("POST", "/projects", json!({"name": "app-one"})),
            409,
        ),
        case(
            "projects/default/edit",
            &[("part", "details"), ("name", "other"), ("providers", "all")],
            ("PATCH", "/projects/default", json!({"name": "other"})),
            409,
        ),
        case(
            "projects/default/delete",
            &[],
            ("DELETE", "/projects/default", json!({})),
            409,
        ),
        case(
            "projects/app-one/delete",
            &[],
            ("DELETE", "/projects/app-one", json!({})),
            409,
        ),
    ]
}

#[tokio::test]
async fn the_ui_and_the_cli_refuse_the_same() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    operator.key("app-one", "taken", None).await;
    let before = operator.everything().await;
    for Case { form, api, status } in cases() {
        let ((action, fields), (method, target, body)) = (form, api);
        let message = operator.refusal(method, target, body).await;
        let reply = operator.post(action, fields).await;
        assert_eq!(reply.status, status, "{action}: {}", reply.body);
        let alert = between(&reply.body, "role=\"alert\"", "</div>");
        assert!(alert.contains(&message), "{action}: {message} in {alert}");
    }

    assert_eq!(operator.everything().await, before);
}

#[tokio::test]
async fn what_is_gone_is_said_to_be() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let account = operator.account("prov", "first").await;
    let key_token = operator.token(&format!("keys/{id}/delete")).await;
    let project_token = operator.token("projects/app-one/new-key").await;
    let store = &operator.ui.gateway.store;
    store.delete_key(id).await.unwrap();
    store.delete_project("app-one").await.unwrap();

    let reply = operator
        .send(&format!("keys/{id}/delete"), &key_token, &[])
        .await;
    assert_eq!(reply.status, 404, "{}", reply.body);
    assert!(reply.body.contains("This key no longer exists."));
    assert!(reply.body.contains("<nav aria-label=\"Projects\""));
    let fields = [("label", "two"), ("providers", "all")];
    let reply = operator
        .send("projects/app-one/new-key", &project_token, &fields)
        .await;
    assert_eq!(reply.status, 404, "{}", reply.body);
    assert!(reply.body.contains("This project no longer exists."));

    let cases = [
        (format!("keys/{id}/edit"), "key"),
        (format!("keys/{id}/enable"), "key"),
        (format!("keys/{id}/replace"), "key"),
        ("keys/999/disable".to_string(), "key"),
        ("keys/x/edit".to_string(), "key"),
        (format!("keys/+{id}/delete"), "key"),
        (format!("keys/0{id}/delete"), "key"),
        ("keys/99999999999999999999/delete".to_string(), "key"),
        ("keys/%FF/delete".to_string(), "key"),
        ("projects/app-one/edit".to_string(), "project"),
        ("projects/app-one/enable".to_string(), "project"),
        ("projects/%FF/delete".to_string(), "project"),
        ("accounts/999/disable".to_string(), "account"),
        ("accounts/x/up".to_string(), "account"),
        (format!("accounts/0{account}/enable"), "account"),
    ];
    for (route, what) in cases {
        let reply = operator.post(&route, &[("providers", "all")]).await;
        assert_eq!(reply.status, 404, "{route}: {}", reply.body);
        let gone = format!("This {what} no longer exists.");
        assert!(reply.body.contains(&gone), "{route}: {}", reply.body);
        assert!(reply.body.contains("<nav aria-label=\"Projects\""));
        if !route.ends_with("enable") && !route.ends_with("up") {
            let reply = operator.get(&route).await;
            assert_eq!(reply.status, 404, "{route}: {}", reply.body);
        }
    }
}
