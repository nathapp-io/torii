//! Keys that expire, and keys that nobody uses.

use std::time::Duration;

use torii::clock::Clock;
use torii::store::{KeyChange, KeyTimes};

use crate::browser::*;

/// A key made `ago`, which works for `more` from now, if that is given.
async fn key(browser: &Browser, label: &str, ago: Duration, more: Option<Duration>) -> i64 {
    let gateway = &browser.ui.gateway;
    let now = gateway.clock.now();
    let times = KeyTimes {
        created: Some(now - ago),
        expires: more.map(|more| now + more),
    };
    let made = gateway
        .store
        .create_key_at("default", label, None, &[], times);
    made.await.unwrap().0.id
}

/// The items of the first page's list, as a reader sees them.
async fn attention(browser: &Browser) -> String {
    let home = browser.page("").await;
    match home.contains("Needs attention") {
        true => text(between(&home, "Needs attention", "</section>")),
        false => String::new(),
    }
}

#[tokio::test]
async fn a_key_says_until_when_it_works() {
    let mut browser = Browser::open().await;
    key(&browser, "plain", DAY, None).await;
    key(&browser, "dated", DAY, Some(45 * DAY)).await;
    let off = key(&browser, "off", DAY, Some(DAY)).await;
    let store = &browser.ui.gateway.store;
    store.set_key_enabled(off, false).await.unwrap();

    let before = browser.page("projects/default").await;
    browser.ui.gateway.clock.advance(45 * DAY);
    // The session has ended too.
    browser.session = browser.ui.sign_in().await;
    let after = browser.page("projects/default").await;

    assert!(row_of(&before, "plain").ends_with("Enabled"));
    let dated = row_of(&before, "dated");
    assert!(
        dated.ends_with("Enabled until 2027-03-01 08:00 UTC"),
        "{dated}"
    );
    let dated = row_of(&after, "dated");
    assert!(dated.ends_with("Expired 08:00 UTC, refused"), "{dated}");
    assert!(row_of(&after, "off").ends_with("Disabled"));
}

#[tokio::test]
async fn a_key_not_used_today_says_when_it_was() {
    let browser = Browser::open().await;
    let today = key(&browser, "today", 9 * DAY, None).await;
    let before = key(&browser, "before", 9 * DAY, None).await;
    let once = key(&browser, "once", 9 * DAY, None).await;
    key(&browser, "never", 9 * DAY, None).await;
    // The clock is at 08:00, so this was yesterday.
    let nine_hours = Duration::from_secs(9 * 3600);
    browser.record(1, browser.row(today, Duration::ZERO)).await;
    browser.record(1, browser.row(before, 3 * DAY)).await;
    browser.record(1, browser.row(once, nine_hours)).await;

    let body = browser.page("projects/default").await;

    assert!(row_of(&body, "today").contains("any 1 none"));
    let before = row_of(&body, "before");
    assert!(
        before.contains("any 0 last used 3 days ago none"),
        "{before}"
    );
    let once = row_of(&body, "once");
    assert!(once.contains("any 0 last used yesterday none"), "{once}");
    assert!(row_of(&body, "never").contains("any 0 never used none"));
}

#[tokio::test]
async fn what_expires_or_lies_idle_needs_attention() {
    let browser = Browser::open().await;
    key(&browser, "ended", 40 * DAY, Some(Duration::ZERO)).await;
    key(&browser, "ending", DAY, Some(7 * DAY)).await;
    key(&browser, "later", DAY, Some(8 * DAY)).await;
    let idle = key(&browser, "idle", 90 * DAY, None).await;
    let busy = key(&browser, "busy", 90 * DAY, None).await;
    key(&browser, "unused", 30 * DAY, None).await;
    key(&browser, "fresh", 29 * DAY, None).await;
    let off = key(&browser, "off", 90 * DAY, Some(Duration::ZERO)).await;
    browser.record(1, browser.row(idle, 30 * DAY)).await;
    browser.record(1, browser.row(busy, 29 * DAY)).await;
    let store = &browser.ui.gateway.store;
    store.set_key_enabled(off, false).await.unwrap();

    let items = attention(&browser).await;

    for said in [
        "Key ended in default Expired 08:00 UTC, so its requests are refused",
        "Key ending in default Expires 2027-01-22 08:00 UTC",
        "Key idle in default Not used for 30 days",
        "Key unused in default Never used, made 30 days ago",
    ] {
        assert!(items.contains(said), "{said}: {items}");
    }
    assert_eq!(items.matches("Key ").count(), 4, "{items}");
}

/// A key from before torii kept when one was made is not called unused.
#[tokio::test]
async fn a_key_of_unknown_age_is_not_idle() {
    let browser = Browser::open().await;
    browser.key("default", "old", &[]).await;

    assert_eq!(attention(&browser).await, "");
}

#[tokio::test]
async fn an_expired_key_is_listed_for_that_only() {
    let browser = Browser::open().await;
    let id = browser.key("default", "dev", &["day:requests=1"]).await;
    browser.record(1, browser.row(id, Duration::ZERO)).await;
    let change = KeyChange {
        expires: Some(Some(browser.ui.gateway.clock.now())),
        ..KeyChange::default()
    };
    browser.ui.gateway.store.edit_key(id, change).await.unwrap();

    let items = attention(&browser).await;

    assert_eq!(items.matches("Key dev").count(), 1, "{items}");
    assert!(items.contains("Expired"), "{items}");
}

#[tokio::test]
async fn the_edit_page_says_when_the_key_was_made() {
    let browser = Browser::open().await;
    let dated = key(&browser, "dated", 3 * DAY, None).await;
    let old = browser.key("default", "old", &[]).await;

    let dated = text(&browser.page(&format!("keys/{dated}/edit")).await);
    let old = text(&browser.page(&format!("keys/{old}/edit")).await);

    assert!(dated.contains("Made: 2027-01-12 08:00 UTC"), "{dated}");
    assert!(old.contains("Made: -"), "{old}");
}
