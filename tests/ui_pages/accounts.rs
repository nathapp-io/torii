//! The provider accounts and the states they are shown in.

use std::time::Duration;

use torii::pool::Outcome;

use crate::browser::*;
use crate::common::ui::*;

#[tokio::test]
async fn accounts_are_shown_by_provider_in_their_order() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "first", "secret-one").await;
    gateway.account("prov", "second", "secret-two").await;
    let key = browser.key("default", "one-dev", &[]).await;
    let id = gateway.store.list_accounts(None).await.unwrap()[1].id;
    gateway
        .store
        .set_account_enabled(id, false, Some("disabled by operator"))
        .await
        .unwrap();
    let mut row = used(browser.row(key, Duration::ZERO), 1234, None);
    row.account_id = Some(id);
    browser.record(1, row).await;

    let body = browser.page("accounts").await;

    assert_eq!(row_of(&body, "first"), "first #1 Ready 0 0");
    let second = row_of(&body, "second");
    assert_eq!(second, "second #2 Disabled by operator 1 1,234");
    assert!(body.find(">first<").unwrap() < body.find(">second<").unwrap());
    for provider in ["prov", "spare"] {
        let command = format!("torii account add {provider} &lt;name&gt;");
        assert!(body.contains(&command), "{body}");
    }
    assert!(!body.contains("secret-one") && !body.contains("secret-two"));
    // No form asks for a name or a secret.
    let main = between(&body, "<main", "</main>");
    assert!(!main.contains("type=\"text\"") && !main.contains("name=\"secret\""));
}

#[tokio::test]
async fn an_account_disabled_without_a_reason_is_only_disabled() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "first", "secret-one").await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    let disabled = gateway.store.set_account_enabled(id, false, None).await;
    assert!(disabled.unwrap());

    let body = browser.page("accounts").await;

    assert_eq!(row_of(&body, "first"), "first #1 Disabled 0 0");
}

#[tokio::test]
async fn a_resting_account_says_until_when_and_why() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    for name in ["spent", "failing", "refusing"] {
        gateway.account("prov", name, "secret").await;
    }
    let accounts = gateway.store.list_accounts(None).await.unwrap();
    let [spent, failing, refusing] = [0, 1, 2].map(|at| gateway.pool.taken(accounts[at].id));
    // The clock is at 08:00 UTC.
    let quota = Outcome::Quota {
        retry_after: Some(Duration::from_secs(3600)),
    };
    gateway.pool.report(spent, &quota).unwrap();
    gateway.pool.report(failing, &Outcome::Transient).unwrap();
    gateway.pool.confirm_rejected(&[refusing]);

    let body = browser.page("accounts").await;

    for (id, name, shown) in [
        (1, "spent", "Resting until 09:00 UTC, out of quota"),
        (2, "failing", "Resting until 08:00 UTC, after an error"),
        (
            3,
            "refusing",
            "Resting until 08:05 UTC, the request was rejected",
        ),
    ] {
        assert_eq!(row_of(&body, name), format!("{name} #{id} {shown} 0 0"));
    }
}

#[tokio::test]
async fn an_account_that_cannot_be_used_says_why() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "refused", "secret").await;
    gateway.db.add_account("prov", "empty", b"").await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    let reason = Some("the provider refused the secret");
    let disabled = gateway.store.set_account_enabled(id, false, reason).await;
    assert!(disabled.unwrap());

    let body = browser.page("accounts").await;

    assert_eq!(
        row_of(&body, "refused"),
        "refused #1 Disabled: the provider refused the secret 0 0"
    );
    assert_eq!(
        row_of(&body, "empty"),
        "empty #2 Disabled: the account has no secret 0 0"
    );
}

#[tokio::test]
async fn a_new_secret_is_given_by_the_number_beside_the_name() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "first", "secret").await;
    let words = "To give an account a new secret, run torii account replace <id> , \
                 with the number beside its name.";

    let body = browser.page("accounts").await;

    let of = |provider: &str| {
        text(between(
            &body,
            &format!("<h2>{provider}</h2>"),
            "</section>",
        ))
    };
    let shown = |provider: &str| of(provider).replace("&lt;", "<").replace("&gt;", ">");
    assert!(shown("prov").contains(words), "{}", shown("prov"));
    // One without an account has none to give it to, and a sign-in has none.
    assert!(!shown("spare").contains("replace"), "{}", shown("spare"));
    assert!(!shown("openai-codex").contains("replace"));
}

#[tokio::test]
async fn with_no_provider_the_accounts_page_says_what_to_do() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let target = format!("{}accounts", session.path);

    let reply = ui.get(&target, Some(&session.cookie)).await;

    assert_eq!(reply.status, 200);
    assert!(
        text(&reply.body).contains("No provider is configured. Add one in the config file"),
        "{}",
        reply.body
    );
    assert!(reply.body.contains("<code>torii reload</code>"));
}
