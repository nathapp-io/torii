//! The page of how each account does.

use std::time::Duration;

use torii::attempts::{Attempts, Came};
use torii::clock::Clock;

use crate::browser::*;

const HOUR: Duration = Duration::from_secs(3600);

fn note(browser: &Browser, id: i64, came: Came, count: u64, took: Option<u64>) {
    let attempts: &Attempts = &browser.ui.gateway.state.attempts;
    let now = browser.ui.gateway.clock.now();
    for _ in 0..count {
        attempts.note(now, id, came, took.map(Duration::from_millis));
    }
}

#[tokio::test]
async fn the_page_shows_what_went_wrong_in_words() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "main", "sk-marker").await;
    gateway.account("prov", "other", "sk-marker").await;
    note(&browser, 1, Came::Ok, 1197, Some(1000)); // within a tenth
    note(&browser, 1, Came::Quota, 2, None);
    note(&browser, 1, Came::NoReply, 1, None);
    note(&browser, 2, Came::Rejected, 1, None);

    let body = browser.page("health").await;

    let main = "main 1,200 0.2% 2 out of quota, 1 without reply 939 ms 939 ms";
    assert_eq!(row_of(&body, "main"), main);
    assert_eq!(
        row_of(&body, "other"),
        "other 1 0.0% 1 rejected as bad requests - -"
    );
    let all = text(between(&body, "<tfoot", "</tfoot>"));
    assert!(all.contains("All 1,201 0.2%"), "{all}");
    let here = r#"/health" aria-current="page""#;
    assert!(body.contains(here), "{body}");
    assert!(!body.contains("sk-marker"), "{body}");
}

#[tokio::test]
async fn a_rare_failure_does_not_read_as_none() {
    let browser = Browser::open().await;
    browser
        .ui
        .gateway
        .account("prov", "main", "sk-marker")
        .await;
    note(&browser, 1, Came::Ok, 4000, Some(1000));
    note(&browser, 1, Came::Error, 1, None);

    let body = browser.page("health").await;

    assert!(row_of(&body, "main").contains("&lt;0.1%") || row_of(&body, "main").contains("<0.1%"));
}

#[tokio::test]
async fn the_time_range_is_a_link_and_an_unknown_one_is_a_day() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "main", "sk-marker").await;
    let old = gateway.clock.now() - 30 * HOUR;
    gateway.state.attempts.note(old, 1, Came::Error, None);

    let day = browser.page("health?since=banana").await;
    let week = browser.page("health?since=7d").await;

    assert_eq!(row_of(&day, "main"), "main 0 - - - -");
    assert!(row_of(&week, "main").starts_with("main 1 100.0% 1 failed at the provider"));
    assert!(day.contains("/health?since=7d"), "{day}");
}

#[tokio::test]
async fn without_accounts_it_says_so() {
    let browser = Browser::open().await;

    let body = browser.page("health").await;

    assert!(body.contains("There are no accounts."), "{body}");
}
