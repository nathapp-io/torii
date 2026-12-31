//! The date until which a key works, in the forms.

use serde_json::json;

use crate::operator::*;

const FIELDS: [(&str, &str); 2] = [("label", "one"), ("providers", "all")];

fn with(expires: &str) -> Vec<(&str, &str)> {
    [&FIELDS[..], &[("expires", expires)]].concat()
}

#[tokio::test]
async fn a_new_key_takes_a_date_or_none() {
    let operator = Operator::open().await;
    let form = operator.page("projects/default/new-key").await;
    assert!(tag_with(&form, "id=\"expires\"").contains("type=\"date\""));

    let dated = operator
        .post("projects/default/new-key", &with("2027-03-01"))
        .await;
    assert_eq!(dated.status, 200, "{}", dated.body);
    let made = operator.find("keys", "label", "one").await.unwrap();
    assert_eq!(made["expires_at"], "2027-03-01T00:00:00Z");

    let mut open = with("");
    open[0].1 = "two";
    operator.post("projects/default/new-key", &open).await;
    let made = operator.find("keys", "label", "two").await.unwrap();
    assert_eq!(made["expires_at"], json!(null));
}

#[tokio::test]
async fn a_date_that_has_passed_is_refused_at_its_field() {
    let operator = Operator::open().await;

    let reply = operator
        .post("projects/default/new-key", &with("2027-01-01"))
        .await;

    assert_eq!(reply.status, 400, "{}", reply.body);
    let field = tag_with(&reply.body, "id=\"expires\"");
    assert!(field.contains("aria-invalid=\"true\""), "{field}");
    assert!(field.contains("value=\"2027-01-01\""), "{field}");
    assert_eq!(operator.listed("keys").await.len(), 0);
}

#[tokio::test]
async fn the_edit_form_changes_only_what_was_changed() {
    let operator = Operator::open().await;
    operator.post("projects/default/new-key", &with("")).await;
    let gateway = &operator.ui.gateway;
    // With a time of day, which a date field cannot show.
    let change = torii::store::KeyChange {
        expires: Some(Some(
            torii::clock::Clock::now(&*gateway.clock) + std::time::Duration::from_secs(86_400),
        )),
        ..Default::default()
    };
    gateway.store.edit_key(1, change).await.unwrap();
    let default = operator.project_id("default").await;
    let sent = |label, expires| {
        [
            ("label", label),
            ("providers", "all"),
            ("project", default.as_str()),
            ("expires", expires),
        ]
    };
    let form = operator.page("keys/1/edit").await;
    assert!(tag_with(&form, "id=\"expires\"").contains("value=\"2027-01-16\""));

    operator
        .post("keys/1/edit", &sent("two", "2027-01-16"))
        .await;
    let renamed = operator.find("keys", "label", "two").await.unwrap();
    assert_eq!(renamed["expires_at"], "2027-01-16T08:00:00Z", "not touched");
    operator
        .post("keys/1/edit", &sent("two", "2027-02-01"))
        .await;
    let moved = operator.find("keys", "label", "two").await.unwrap();
    assert_eq!(moved["expires_at"], "2027-02-01T00:00:00Z");
    operator.post("keys/1/edit", &sent("two", "")).await;

    let open = operator.find("keys", "label", "two").await.unwrap();
    assert_eq!(open["expires_at"], json!(null));
}

/// Else saving an old form would undo what was set since.
#[tokio::test]
async fn a_form_from_before_the_expiry_was_changed_is_stale() {
    let operator = Operator::open().await;
    operator.post("projects/default/new-key", &with("")).await;
    let form = operator.page("keys/1/edit").await;
    let (token, seen) = (token_of(&form), seen_of(&form));
    let default = operator.project_id("default").await;
    let change = torii::store::KeyChange {
        expires: Some(Some(torii::clock::Clock::now(&*operator.ui.gateway.clock))),
        ..Default::default()
    };
    operator.ui.gateway.store.edit_key(1, change).await.unwrap();

    let mut fields = with("");
    fields.extend([("project", default.as_str()), ("seen", seen.as_str())]);
    let reply = operator.send("keys/1/edit", &token, &fields).await;

    assert_eq!(reply.status, 409, "{}", reply.body);
    let kept = operator.find("keys", "label", "one").await.unwrap();
    assert!(kept["expires_at"].is_string(), "{kept}");
}
