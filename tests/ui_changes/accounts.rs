//! Accounts: their order, waking them and deleting them.

use std::time::Duration;

use torii::pool::Outcome;

use crate::operator::*;

/// The tag of the link on the accounts page that deletes the account `name`.
fn delete_link(body: &str, name: &str) -> String {
    tag_with(body, &format!("aria-label=\"Delete {name}\"")).to_string()
}

/// The question about deleting the account `id`, without the side list.
async fn question(operator: &Operator, id: i64) -> String {
    let route = format!("accounts/{id}/delete");
    main_of(&operator.page(&route).await).to_string()
}

#[tokio::test]
async fn moving_an_account_keeps_all_of_them() {
    let operator = Operator::open().await;
    let first = operator.account("prov", "first").await;
    let second = operator.account("prov", "second").await;
    let token = operator.token("accounts").await;
    operator.account("prov", "third").await;

    let down = format!("accounts/{first}/down");
    let reply = operator.send(&down, &token, &[]).await;

    assert_eq!(operator.led_to(&reply), "accounts");
    assert_eq!(operator.names().await, ["second", "first", "third"]);

    // At once, each with a page of its own.
    let third = operator.find("accounts", "name", "third").await.unwrap();
    let up = format!("accounts/{}/up", third["id"]);
    let other = format!("accounts/{second}/down");
    let tokens = (
        operator.token("accounts").await,
        operator.token("accounts").await,
    );
    let (one, two) = tokio::join!(
        operator.send(&up, &tokens.0, &[]),
        operator.send(&other, &tokens.1, &[]),
    );
    assert_eq!((one.status, two.status), (303, 303));
    let mut names = operator.names().await;
    names.sort();
    assert_eq!(names, ["first", "second", "third"]);
}

#[tokio::test]
async fn moving_past_either_end_changes_nothing() {
    let (log, _guard) = capture();
    let operator = Operator::open().await;
    let first = operator.account("prov", "first").await;
    let last = operator.account("prov", "last").await;

    for route in [
        format!("accounts/{first}/up"),
        format!("accounts/{last}/down"),
    ] {
        let reply = operator.post(&route, &[]).await;
        assert_eq!(operator.led_to(&reply), "accounts");
    }

    assert_eq!(log.changes(), Vec::<String>::new());
    assert_eq!(operator.names().await, ["first", "last"]);
}

#[tokio::test]
async fn enabling_also_ends_a_rest() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let pool = &operator.ui.gateway.pool;
    let quota = Outcome::Quota {
        retry_after: Some(Duration::from_secs(3600)),
    };
    pool.report(pool.taken(id), &quota).unwrap();

    let body = operator.page("accounts").await;
    assert!(body.contains("Enable also ends a rest."), "{body}");
    let reply = operator.post(&format!("accounts/{id}/enable"), &[]).await;
    let page = operator.page(&operator.led_to(&reply)).await;

    assert!(page.contains("Any rest it had is over."), "{page}");
    let account = operator.find("accounts", "name", "first").await.unwrap();
    assert_eq!(account["state"], "active");
}

#[tokio::test]
async fn an_account_without_a_secret_is_not_offered_to_enable() {
    let operator = Operator::open().await;
    operator
        .ui
        .gateway
        .db
        .add_account("prov", "empty", b"")
        .await;
    let account = operator.find("accounts", "name", "empty").await.unwrap();
    let route = format!("accounts/{}/enable", account["id"]);

    let body = operator.page("accounts").await;
    assert!(!body.contains(&route), "{body}");

    let reply = operator.post(&route, &[]).await;
    assert_eq!(reply.status, 409, "{}", reply.body);
    let alert = between(&reply.body, "role=\"alert\"", "</div>");
    assert!(alert.contains("The account has no secret"), "{alert}");
}

/// AC-1: an account that is in use is offered to delete.
#[tokio::test]
async fn the_accounts_page_links_to_delete_for_an_enabled_account() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let base = &operator.session.path;

    let body = operator.page("accounts").await;

    let link = delete_link(&body, "first");
    assert!(link.starts_with("<a "), "{link}");
    assert!(
        link.contains(&format!("href=\"{base}accounts/{id}/delete\"")),
        "{link}"
    );
    // After the other actions of the account.
    let disable = body.find("aria-label=\"Disable first\"").unwrap();
    let delete = body.find("aria-label=\"Delete first\"").unwrap();
    assert!(disable < delete, "{body}");
}

/// AC-2: an account that is disabled is offered to delete too.
#[tokio::test]
async fn the_accounts_page_links_to_delete_for_a_disabled_account() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let reply = operator.post(&format!("accounts/{id}/disable"), &[]).await;
    operator.led_to(&reply);
    let base = &operator.session.path;

    let body = operator.page("accounts").await;

    let link = delete_link(&body, "first");
    assert!(link.starts_with("<a "), "{link}");
    assert!(
        link.contains(&format!("href=\"{base}accounts/{id}/delete\"")),
        "{link}"
    );
    assert!(!body.contains("aria-label=\"Disable first\""), "{body}");
}

#[tokio::test]
async fn an_account_in_any_other_state_is_offered_to_delete() {
    let operator = Operator::open().await;
    let cooling = operator.account("prov", "cooling").await;
    operator
        .ui
        .gateway
        .db
        .add_account("prov", "broken", b"not sealed by this key")
        .await;
    let pool = &operator.ui.gateway.pool;
    let quota = Outcome::Quota {
        retry_after: Some(Duration::from_secs(3600)),
    };
    pool.report(pool.taken(cooling), &quota).unwrap();

    let body = operator.page("accounts").await;

    for name in ["cooling", "broken"] {
        let link = delete_link(&body, name);
        assert!(
            link.starts_with("<a ") && link.contains("/delete\""),
            "{link}"
        );
    }
}

/// AC-3: the question names the account.
#[tokio::test]
async fn the_question_to_delete_an_account_names_it() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let reply = operator.get(&format!("accounts/{id}/delete")).await;

    assert_eq!(reply.status, 200, "{}", reply.body);
    let page = &reply.body;
    assert!(
        page.contains("<h1>Delete the account first?</h1>"),
        "{page}"
    );
    assert!(
        page.contains("<title>Delete the account first? - torii</title>"),
        "{page}"
    );
}

/// AC-4: one button, and what it says.
#[tokio::test]
async fn the_question_to_delete_an_account_has_one_button() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;

    let page = question(&operator, id).await;

    assert_eq!(page.matches("<button").count(), 1, "{page}");
    assert!(page.contains(">Delete the account</button>"), "{page}");
    let button = tag_with(&page, "<button");
    assert!(button.contains("class=\"danger\""), "{button}");
}

/// AC-5: Cancel leads back to the accounts page.
#[tokio::test]
async fn the_question_to_delete_an_account_can_be_left() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let base = &operator.session.path;

    let page = question(&operator, id).await;

    let cancel = tag_with(&page, ">Cancel</a>");
    assert!(cancel.starts_with("<a "), "{cancel}");
    assert!(
        cancel.contains(&format!("href=\"{base}accounts\"")),
        "{cancel}"
    );
}

/// AC-6: the provider of the account is named.
#[tokio::test]
async fn the_question_to_delete_an_account_names_its_provider() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;

    let page = question(&operator, id).await;

    assert!(
        page.contains("It is an account of the provider prov."),
        "{page}"
    );
}

/// AC-7: that the usage stays.
#[tokio::test]
async fn the_question_to_delete_an_account_says_the_usage_stays() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;

    let page = question(&operator, id).await;

    assert!(
        page.contains("This cannot be undone. Its usage stays in the reports."),
        "{page}"
    );
}

/// AC-8: that the secret still works at the provider.
#[tokio::test]
async fn the_question_to_delete_an_account_says_the_secret_stays_valid() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;

    let page = question(&operator, id).await;

    let line = "Its key or sign-in stays valid at the provider until you revoke it there.";
    assert!(page.contains(line), "{page}");
}

/// AC-9: looking at the question changes nothing.
#[tokio::test]
async fn the_question_to_delete_an_account_changes_nothing() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let before = operator.everything().await;

    question(&operator, id).await;

    assert_eq!(operator.everything().await, before);
    let account = operator.find("accounts", "name", "first").await.unwrap();
    assert_eq!(account["state"], "active");
    let body = operator.page("accounts").await;
    assert!(delete_link(&body, "first").starts_with("<a "), "{body}");
}

/// AC-10: the accounts page says that it is done.
#[tokio::test]
async fn deleting_an_account_says_so_on_the_accounts_page() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    operator.account("prov", "second").await;

    let reply = operator.post(&format!("accounts/{id}/delete"), &[]).await;

    assert_eq!(operator.led_to(&reply), "accounts");
    let page = operator.page("accounts").await;
    let said = between(&page, "role=\"status\"", "</div>");
    assert!(said.contains("The account first is deleted."), "{said}");
    // The rest of the provider is still there.
    assert!(delete_link(&page, "second").starts_with("<a "), "{page}");
}

/// AC-11: the admin API does not list it any more.
#[tokio::test]
async fn a_deleted_account_is_no_longer_listed() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    operator.account("prov", "second").await;

    let reply = operator.post(&format!("accounts/{id}/delete"), &[]).await;
    operator.led_to(&reply);

    let listed = operator.listed("accounts").await;
    let names: Vec<&str> = listed.iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["second"], "{listed:?}");
}

/// AC-12: one line is logged, as the web UI.
#[tokio::test]
async fn deleting_an_account_in_the_ui_is_logged_once() {
    let (log, _guard) = capture();
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;

    let reply = operator.post(&format!("accounts/{id}/delete"), &[]).await;
    operator.led_to(&reply);

    let changes = log.changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    let line = &changes[0];
    assert!(line.contains("account deleted"), "{line}");
    assert!(line.contains(&format!("account_id={id}")), "{line}");
    assert!(line.contains("by=\"ui\""), "{line}");
}

/// AC-13: without the token of the page, nothing is deleted.
#[tokio::test]
async fn deleting_an_account_without_the_token_changes_nothing() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let target = format!("{}accounts/{id}/delete", operator.session.path);

    let reply = operator
        .ui
        .post(&target, Some(&operator.session.cookie), "")
        .await;

    assert_eq!(reply.status, 409, "{}", reply.body);
    assert_eq!(operator.names().await, ["first"]);
}

/// AC-14: an account that is gone already.
#[tokio::test]
async fn deleting_an_account_that_is_gone_says_so() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;
    let token = operator.token(&format!("accounts/{id}/delete")).await;
    let store = &operator.ui.gateway.store;
    store.delete_account(id).await.unwrap();
    let before = operator.everything().await;

    let reply = operator
        .send(&format!("accounts/{id}/delete"), &token, &[])
        .await;

    assert_eq!(reply.status, 404, "{}", reply.body);
    assert!(
        reply.body.contains("This account no longer exists."),
        "{}",
        reply.body
    );
    assert_eq!(operator.everything().await, before);
}

#[tokio::test]
async fn the_last_account_of_a_provider_can_be_deleted() {
    let operator = Operator::open().await;
    let id = operator.account("prov", "first").await;

    let reply = operator.post(&format!("accounts/{id}/delete"), &[]).await;

    assert_eq!(operator.led_to(&reply), "accounts");
    assert_eq!(operator.names().await, Vec::<String>::new());
    let page = operator.page("accounts").await;
    assert!(page.contains("No account yet."), "{page}");
}

#[tokio::test]
async fn an_account_of_a_provider_not_in_the_config_can_be_deleted() {
    let operator = Operator::open().await;
    let id = operator.account("removed", "left").await;
    let reply = operator.post(&format!("accounts/{id}/delete"), &[]).await;

    assert_eq!(operator.led_to(&reply), "accounts");
    assert_eq!(operator.names().await, Vec::<String>::new());
    assert!(!operator.page("accounts").await.contains("removed"));
}
