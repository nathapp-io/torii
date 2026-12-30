//! What the forms and questions show.

use serde_json::json;

use crate::operator::*;

#[tokio::test]
async fn a_refused_form_keeps_what_was_typed() {
    let operator = Operator::open().await;
    let fields = [
        ("name", "Bad Name"),
        ("providers", "only"),
        ("provider", "spare"),
        ("day.requests", "1,000"),
        ("week.cost", "ten"),
    ];

    let reply = operator.post("new-project", &fields).await;

    assert_eq!(reply.status, 400, "{}", reply.body);
    let body = main_of(&reply.body);
    assert!(tag_with(body, "id=\"name\"").contains("value=\"Bad Name\""));
    assert!(tag_with(body, "id=\"name\"").contains("aria-invalid=\"true\""));
    assert!(tag_with(body, "value=\"only\"").contains("checked"));
    assert!(!tag_with(body, "value=\"all\"").contains("checked"));
    assert!(tag_with(body, "value=\"spare\"").contains("checked"));
    assert!(!tag_with(body, "value=\"prov\"").contains("checked"));
    assert!(tag_with(body, "name=\"day.requests\"").contains("value=\"1,000\""));
    assert!(tag_with(body, "name=\"week.cost\"").contains("value=\"ten\""));
    let alert = between(body, "role=\"alert\"", "</div>");
    assert!(alert.contains("href=\"#name\""), "{alert}");
    assert!(body.find("role=\"alert\"").unwrap() < body.find("<form").unwrap());

    // The new page has a new token, and a wrong ceiling is linked to its cell.
    let mut fields = fields;
    fields[0] = ("name", "app-one");
    let token = token_of(&reply.body);
    let reply = operator.send("new-project", &token, &fields).await;
    assert_eq!(reply.status, 400, "{}", reply.body);
    let alert = between(&reply.body, "role=\"alert\"", "</div>");
    assert!(alert.contains("href=\"#week-cost\""), "{alert}");
    assert!(alert.contains("must be a number greater than 0"), "{alert}");
}

#[tokio::test]
async fn an_edit_that_is_refused_keeps_what_was_typed() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    operator.key("default", "taken", None).await;
    let id = operator.key("default", "one-dev", None).await;
    let app = operator.project_id("app-one").await;
    let fields = [
        ("label", "taken"),
        ("project", app.as_str()),
        ("providers", "all"),
    ];

    let reply = operator.post(&format!("keys/{id}/edit"), &fields).await;

    assert_eq!(reply.status, 409, "{}", reply.body);
    assert!(tag_with(&reply.body, "id=\"label\"").contains("value=\"taken\""));
    let chosen = format!("value=\"{app}\"");
    assert!(tag_with(&reply.body, &chosen).contains("selected"));
}

#[tokio::test]
async fn ticks_are_never_dropped_for_every_provider() {
    let operator = Operator::open().await;
    let fields = [("label", "two"), ("providers", "all"), ("provider", "prov")];

    let reply = operator.post("projects/default/new-key", &fields).await;

    assert_eq!(reply.status, 400, "{}", reply.body);
    assert_eq!(operator.listed("keys").await.len(), 0);

    // None ticked is what the function says it is: no provider, not every one.
    let fields = [("label", "two"), ("providers", "only")];
    let reply = operator.post("projects/default/new-key", &fields).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let made = operator.find("keys", "label", "two").await.unwrap();
    assert_eq!(made["providers"], json!([]));

    // Nor from a form that edits, where every provider was chosen before.
    let fields = [("providers", "all"), ("provider", "prov")];
    let reply = operator.post("projects/default/edit", &fields).await;
    assert_eq!(reply.status, 400, "{}", reply.body);

    // Lifting a stored list, with its boxes still ticked, is not a mistake.
    let id = operator.key("default", "one", Some(&["prov"])).await;
    let fields = [("providers", "all"), ("provider", "prov")];
    let reply = operator.post(&format!("keys/{id}/edit"), &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/default");
    let made = operator.find("keys", "label", "one").await.unwrap();
    assert_eq!(made["providers"], json!(null));
}

#[tokio::test]
async fn renaming_leaves_an_unconfigured_provider() {
    let operator = Operator::open().await;
    let id = operator.key("default", "one-dev", Some(&["gone"])).await;
    let action = format!("keys/{id}/edit");
    let default = operator.project_id("default").await;

    let body = operator.page(&action).await;

    assert!(body.contains("not in the config"), "{body}");
    assert!(tag_with(&body, "value=\"gone\"").contains("checked"));
    let fields = [
        ("label", "one-old"),
        ("project", default.as_str()),
        ("providers", "only"),
        ("provider", "gone"),
    ];
    let reply = operator.post(&action, &fields).await;
    assert_eq!(operator.led_to(&reply), "projects/default");
    let made = operator.find("keys", "label", "one-old").await.unwrap();
    assert_eq!(made["providers"], json!(["gone"]));
}

#[tokio::test]
async fn an_unreadable_limit_can_be_set_anew() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let broken =
        "UPDATE projects SET limits = 'broken', providers = 'broken' WHERE name = 'app-one';
         UPDATE gateway_keys SET limits = 'broken' WHERE label = 'one-dev'";
    operator.ui.gateway.db.execute(broken, broken).await;

    for page in [
        "projects/app-one/edit".to_string(),
        format!("keys/{id}/edit"),
    ] {
        let body = operator.page(&page).await;
        assert!(body.contains("stored limits cannot be read"), "{body}");
    }
    let fields = [("providers", "all"), ("day.requests", "3")];
    let reply = operator.post(&format!("keys/{id}/edit"), &fields).await;
    operator.led_to(&reply);
    // A list that cannot be read is chosen anew, and never assumed.
    let body = operator.page("projects/app-one/edit").await;
    assert!(body.contains("stored list cannot be read"), "{body}");
    assert!(!tag_with(&body, "value=\"all\"").contains("checked"));
    assert!(!tag_with(&body, "value=\"only\"").contains("checked"));
    let reply = operator
        .post("projects/app-one/edit", &[("day.requests", "3")])
        .await;
    assert_eq!(reply.status, 400, "{}", reply.body);
    let reply = operator.post("projects/app-one/edit", &fields).await;
    operator.led_to(&reply);

    let project = operator.find("projects", "name", "app-one").await.unwrap();
    assert_eq!(project["limits"], json!(["day:requests=3"]));
    assert_eq!(project["providers"], json!(null));
    let key = operator.find("keys", "label", "one-dev").await.unwrap();
    assert_eq!(key["limits"], json!(["day:requests=3"]));
}

#[tokio::test]
async fn disabling_asks_first_and_says_what_stops() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    let id = operator.key("app-one", "one-dev", None).await;
    let account = operator.account("prov", "first").await;
    let questions = [
        (
            format!("keys/{id}/replace"),
            "The old key stops working at once.",
        ),
        (
            format!("keys/{id}/disable"),
            "Requests with this key will be refused.",
        ),
        (
            format!("keys/{id}/delete"),
            "This cannot be undone. Its usage stays in the reports.",
        ),
        (
            "projects/app-one/disable".to_string(),
            "Requests with its keys will be refused.",
        ),
        (
            format!("accounts/{account}/disable"),
            "torii will send no requests to this account",
        ),
    ];
    let before = operator.everything().await;

    for (page, warning) in questions {
        let reply = operator.page(&page).await;
        let body = main_of(&reply);
        assert!(body.contains(warning), "{page}: {body}");
        let named = match page.split('/').next().unwrap() {
            "keys" => ["one-dev", "app-one"],
            "projects" => ["app-one", "app-one"],
            _ => ["first", "prov"],
        };
        assert!(named.iter().all(|name| body.contains(name)), "{body}");
        assert_eq!(body.matches("<button").count(), 1, "{body}");
        assert!(body.contains(">Cancel</a>"), "{body}");
    }

    assert_eq!(operator.everything().await, before);
}

#[tokio::test]
async fn what_can_never_work_is_not_offered() {
    let operator = Operator::open().await;
    operator.project("app-one").await;
    operator.key("app-one", "one-dev", None).await;
    let first = operator.account("prov", "first").await;
    let last = operator.account("prov", "last").await;
    let left = operator.account("removed", "left").await;
    let other = operator.account("removed", "other").await;
    let path = &operator.session.path;

    let default = operator.page("projects/default").await;
    assert!(!default.contains("projects/default/delete"), "{default}");
    assert!(default.contains("projects/default/edit"), "{default}");
    assert!(default.contains("projects/default/new-key"), "{default}");
    let edit = operator.page("projects/default/edit").await;
    assert!(!edit.contains("name=\"name\""), "{edit}");

    let used = operator.page("projects/app-one").await;
    assert!(!used.contains("projects/app-one/delete"), "{used}");
    assert!(
        used.contains("cannot be deleted while it has keys"),
        "{used}"
    );
    let question = operator.page("projects/app-one/delete").await;
    assert!(!main_of(&question).contains("<button"), "{question}");

    let accounts = operator.page("accounts").await;
    let offered = |route: String| accounts.contains(&format!("action=\"{path}{route}\""));
    assert!(!offered(format!("accounts/{first}/up")));
    assert!(offered(format!("accounts/{first}/down")));
    assert!(offered(format!("accounts/{last}/up")));
    assert!(!offered(format!("accounts/{last}/down")));
    for id in [left, other] {
        assert!(!offered(format!("accounts/{id}/up")));
        assert!(!offered(format!("accounts/{id}/down")));
    }
}

#[tokio::test]
async fn the_pages_lead_to_every_form() {
    let operator = Operator::open().await;
    let id = operator.key("default", "one-dev", None).await;
    let path = &operator.session.path;

    let all = operator.page("").await;
    let project = operator.page("projects/default").await;

    assert!(all.matches(&format!("href=\"{path}new-project\"")).count() >= 2);
    for route in ["edit", "replace", "disable", "delete"] {
        let link = format!("href=\"{path}keys/{id}/{route}\"");
        assert!(project.contains(&link), "{link}: {project}");
    }
    let disable = format!("href=\"{path}projects/default/disable\"");
    assert!(project.contains(&disable), "{project}");
    let store = &operator.ui.gateway.store;
    store.set_key_enabled(id, false).await.unwrap();
    store.set_project_enabled("default", false).await.unwrap();
    let project = operator.page("projects/default").await;
    for route in [
        format!("keys/{id}/enable"),
        "projects/default/enable".into(),
    ] {
        let form = format!("action=\"{path}{route}\"");
        assert!(project.contains(&form), "{form}: {project}");
    }
    // In the heading it looks like the buttons beside it.
    let enable = tag_with(&project, "aria-label=\"Enable default\"");
    assert!(enable.contains("class=\"plain\""), "{enable}");
}

#[tokio::test]
async fn a_comma_that_does_not_group_thousands_is_refused() {
    let operator = Operator::open().await;
    let fields = [
        ("name", "app-one"),
        ("providers", "all"),
        ("day.cost", "1,5"),
    ];

    let reply = operator.post("new-project", &fields).await;

    assert_eq!(reply.status, 400, "{}", reply.body);
    let alert = between(&reply.body, "role=\"alert\"", "</div>");
    assert!(alert.contains("must be a number greater than 0"), "{alert}");
    assert!(alert.contains("href=\"#day-cost\""), "{alert}");
    assert_eq!(operator.find("projects", "name", "app-one").await, None);
}
