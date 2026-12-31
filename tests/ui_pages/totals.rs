//! The figures above the projects, and the requests that were refused.

use std::time::Duration;

use torii::clock::Clock;
use torii::refusals::Reason;

use crate::browser::*;

const HOUR: Duration = Duration::from_secs(3600);

/// The figures as a reader sees them.
fn totals(home: &str) -> String {
    text(between(home, "<dl class=\"totals\"", "</dl>"))
}

fn refuse(browser: &Browser, ago: Duration, key: Option<i64>, count: u64) {
    let gateway = &browser.ui.gateway;
    let reason = key.map_or(Reason::UnknownKey, |_| Reason::Limit);
    for _ in 0..count {
        let at = gateway.clock.now() - ago;
        gateway.state.refusals.note(at, key, reason);
    }
}

#[tokio::test]
async fn the_first_page_starts_with_the_totals_of_all_projects() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    browser.project("app", &[]).await;
    let one = browser.key("default", "one", &[]).await;
    let two = browser.key("app", "two", &[]).await;
    for name in ["first", "second", "third"] {
        gateway.account("prov", name, "secret").await;
    }
    let off = gateway.store.list_accounts(None).await.unwrap()[0].id;
    let off = gateway.store.set_account_enabled(off, false, None).await;
    assert!(off.unwrap());
    let row = |key, ago, cost| used(browser.row(key, ago), 10, Some(cost));
    browser.record(2, row(one, Duration::ZERO, 0.5)).await;
    browser.record(1, row(two, Duration::ZERO, 0.2)).await;
    browser.record(1, row(two, 10 * DAY, 12.0)).await;
    refuse(&browser, HOUR, Some(one), 39);
    refuse(&browser, Duration::ZERO, None, 2);
    refuse(&browser, 9 * HOUR, Some(one), 100);

    let seen = totals(&browser.page("").await);

    let expected = "Requests today 3 Refused today 41 \
                    Cost today $1.20 this month $13.20 Accounts ready 2 of 3";
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn totals_say_what_is_not_known() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one", &[]).await;
    let seen = totals(&browser.page("").await);
    assert!(seen.contains("Cost today $0 this month $0"), "{seen}");

    let mut speech = browser.row(key, Duration::ZERO);
    speech.billable = true;
    browser.record(1, speech).await;
    browser.ui.gateway.clock.advance(Duration::from_secs(6));
    let seen = totals(&browser.page("").await);
    assert!(
        seen.contains("Cost today unknown this month unknown"),
        "{seen}"
    );

    let priced = used(browser.row(key, Duration::ZERO), 10, Some(1.5));
    browser.record(1, priced).await;
    let unpriced = used(browser.row(key, Duration::ZERO), 10, None);
    browser.record(1, unpriced).await;
    browser.ui.gateway.clock.advance(Duration::from_secs(6));
    let seen = totals(&browser.page("").await);
    assert!(seen.contains("Cost today $1.50 (partial)"), "{seen}");
}

#[tokio::test]
async fn without_the_numbers_the_page_is_shown_all_the_same() {
    let browser = Browser::open().await;
    let away = "ALTER TABLE refusals RENAME TO gone";
    browser.ui.gateway.db.execute(away, away).await;
    let drop = "DROP TABLE ledger";
    browser.ui.gateway.db.execute(drop, drop).await;

    let home = browser.page("").await;

    let seen = totals(&home);
    let expected = "Requests today - Refused today - Cost today - this month - Accounts ready 0";
    assert_eq!(seen, expected);
    assert!(home.contains(">default<"), "{home}");
}

#[tokio::test]
async fn refused_requests_stand_beside_those_of_today() {
    let browser = Browser::open().await;
    browser.project("app", &[]).await;
    let one = browser.key("app", "one", &[]).await;
    let two = browser.key("app", "two", &[]).await;
    browser.key("app", "calm", &[]).await;
    browser.record(3, browser.row(one, Duration::ZERO)).await;
    refuse(&browser, HOUR, Some(one), 39);
    refuse(&browser, HOUR, Some(two), 1);

    let home = browser.page("").await;
    let page = browser.page("projects/app").await;

    let app = row_of(&home, "app");
    assert!(app.starts_with("app 3 3 40 refused"), "{app}");
    assert!(!row_of(&home, "default").contains("refused"));
    let row = row_of(&page, "one");
    assert!(row.contains("any 3 39 refused none"), "{row}");
    assert!(row_of(&page, "two").contains("1 refused"));
    assert!(!row_of(&page, "calm").contains("refused"));
}

#[tokio::test]
async fn many_unknown_keys_need_attention() {
    let browser = Browser::open().await;
    refuse(&browser, HOUR, None, 10);
    refuse(&browser, Duration::ZERO, None, 9);
    refuse(&browser, 2 * HOUR, None, 500);
    assert!(!browser.page("").await.contains("Needs attention"));

    refuse(&browser, Duration::ZERO, None, 1);

    let home = browser.page("").await;
    let items = text(between(&home, "Needs attention", "</section>"));
    let said = "Unknown keys 20 requests with a key that torii does not know since 07:00 UTC";
    assert!(items.contains(said), "{items}");
}
