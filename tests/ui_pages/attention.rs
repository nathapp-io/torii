//! What the first page says needs the operator, and the shares of usage.

use std::time::Duration;

use torii::pool::Outcome;

use crate::browser::*;

const TITLE: &str = "Needs attention";

#[tokio::test]
async fn the_first_page_lists_what_needs_the_operator() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    browser.project("shared", &["day:requests=1"]).await;
    browser.project("own", &[]).await;
    browser.project("off", &["day:requests=1"]).await;
    let shared = browser.key("shared", "shared-dev", &[]).await;
    let own = browser.key("own", "own-dev", &["day:requests=1"]).await;
    let off = browser.key("off", "off-dev", &["day:requests=1"]).await;
    for key in [shared, own, off] {
        browser.record(1, browser.row(key, Duration::ZERO)).await;
    }
    let store = &gateway.store;
    store.set_project_enabled("off", false).await.unwrap();
    store.set_key_enabled(off, false).await.unwrap();
    for name in ["ready", "spent", "stopped", "refused"] {
        gateway.account("prov", name, "secret").await;
    }
    gateway.account("spare", "only", "secret").await;
    let accounts = store.list_accounts(None).await.unwrap();
    let id = |name: &str| accounts.iter().find(|a| a.name == name).unwrap().id;
    let quota = Outcome::Quota {
        retry_after: Some(Duration::from_secs(3600)),
    };
    let taken = gateway.pool.taken(id("spent"));
    gateway.pool.report(taken, &quota).unwrap();
    for (name, reason) in [
        ("stopped", "disabled by operator"),
        ("only", "disabled by operator"),
        ("refused", "the provider refused the secret"),
    ] {
        let set = store.set_account_enabled(id(name), false, Some(reason));
        assert!(set.await.unwrap());
    }

    let body = browser.page("").await;

    let list = between(&body, TITLE, "</section>");
    let items: Vec<String> = list
        .split("<li>")
        .skip(1)
        .map(|item| text(item.split("</li>").next().unwrap()))
        .collect();
    let path = &browser.session.path;
    assert_eq!(
        items,
        [
            "Provider spare No account can be used, so its requests fail.",
            "Account refused of prov Disabled: the provider refused the secret",
            "Account spent of prov Resting until 09:00 UTC, out of quota",
            "Project shared Limit reached, refused until 2027-01-16 00:00 UTC",
            "Key own-dev in own Limit reached, refused until 2027-01-16 00:00 UTC",
        ]
    );
    assert!(list.contains(&format!("href=\"{path}accounts\"")), "{list}");
    assert!(list.contains(&format!("href=\"{path}projects/own\"")));
}

#[tokio::test]
async fn nothing_is_said_when_all_is_well() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "first", "secret").await;
    browser.key("default", "one-dev", &["day:requests=5"]).await;

    let body = browser.page("").await;

    // A provider that was never given an account is no surprise.
    assert!(!body.contains(TITLE), "{body}");
}

#[tokio::test]
async fn usage_shows_the_share_of_each_row() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    for (model, count) in [("aa", 3), ("bb", 1)] {
        let mut row = browser.row(key, Duration::ZERO);
        row.model = Some(model.to_string());
        browser.record(count, row).await;
    }

    let body = browser.page("usage?by=model").await;
    let one = browser.page("usage?by=project").await;

    let main = between(&body, "<main", "</main>");
    assert!(main.contains("width=\"75.0%\""), "{main}");
    assert!(main.contains("width=\"25.0%\""), "{main}");
    // The total, and a row that is alone, are always all of it.
    assert_eq!(main.matches("<svg").count(), 2, "{main}");
    assert!(!between(&one, "<main", "</main>").contains("<svg"));
}

fn items(body: &str) -> Vec<String> {
    let list = between(body, TITLE, "</section>");
    let items = list.split("<li>").skip(1);
    items
        .map(|item| text(item.split("</li>").next().unwrap()))
        .collect()
}

#[tokio::test]
async fn a_provider_whose_accounts_only_rest_is_not_said_to_fail() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "first", "secret").await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    let taken = gateway.pool.taken(id);
    gateway.pool.report(taken, &Outcome::Transient).unwrap();

    let body = browser.page("").await;

    let shown = "Account first of prov Resting until 08:00 UTC, after an error";
    assert_eq!(items(&body), [shown]);
}

#[tokio::test]
async fn limits_that_cannot_be_read_are_said_to_refuse() {
    let browser = Browser::open().await;
    browser.project("app-one", &[]).await;
    browser.key("default", "one-dev", &[]).await;
    let broken = "UPDATE projects SET limits = 'broken' WHERE name = 'app-one';
         UPDATE gateway_keys SET limits = 'broken' WHERE label = 'one-dev'";
    browser.ui.gateway.db.execute(broken, broken).await;

    let body = browser.page("").await;
    let project = browser.page("projects/default").await;

    let says = "Its limits cannot be read, so its requests fail.";
    let project_item = format!("Project app-one {says}");
    let key_item = format!("Key one-dev in default {says}");
    assert_eq!(items(&body), [project_item, key_item]);
    let row = row_of(&project, "one-dev");
    assert!(row.ends_with("Limits unreadable, requests fail"), "{row}");
}

#[tokio::test]
async fn a_key_is_refused_until_its_project_lets_it_in_too() {
    let browser = Browser::open().await;
    browser.project("app-one", &["month:requests=1"]).await;
    let limits = ["day:requests=1"];
    let key = browser.key("app-one", "one-dev", &limits).await;
    browser.record(1, browser.row(key, Duration::ZERO)).await;

    let all = browser.page("").await;
    let project = browser.page("projects/app-one").await;

    let until = "Limit reached, refused until 2027-02-01 00:00 UTC";
    let key_item = format!("Key one-dev in app-one {until}");
    assert!(items(&all).contains(&key_item), "{:?}", items(&all));
    assert!(row_of(&project, "one-dev").ends_with(until));

    // Of a disabled project it is refused with no end.
    let store = &browser.ui.gateway.store;
    store.set_project_enabled("app-one", false).await.unwrap();
    let all = browser.page("").await;
    let project = browser.page("projects/app-one").await;
    assert!(!all.contains(TITLE), "{all}");
    assert!(row_of(&project, "one-dev").ends_with("Limit reached"));
}
