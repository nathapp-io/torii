//! The usage over time, and the time ranges it is of.

use std::time::Duration;

use crate::browser::*;

const HOUR: Duration = Duration::from_secs(3600);
const MINUTE: Duration = Duration::from_secs(60);

/// The clock is on Friday 2027-01-15, 08:00.
async fn with_usage() -> Browser {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    for (model, count, ago, cost) in [
        ("aa", 1, Duration::ZERO, Some(1.0)),
        ("aa", 4, 3 * DAY, Some(0.5)),
        ("bb", 2, 3 * DAY, None),
    ] {
        let mut row = used(browser.row(key, ago), 5000, cost);
        row.model = Some(model.to_string());
        browser.record(count, row).await;
    }
    browser
}

#[tokio::test]
async fn the_usage_page_shows_each_day() {
    let browser = with_usage().await;

    let body = browser.page("usage?by=model&since=7d").await;

    let chart = between(&body, "<section class=\"chart\"", "</section>");
    assert!(text(chart).contains("7 requests in 7 days"), "{chart}");
    let said = "aria-label=\"Requests per day from 9 Jan to 15 Jan. \
                Most: 6 on 12 Jan. The table below has every figure.\"";
    assert!(chart.contains(said), "{chart}");
    assert_eq!(chart.matches("class=\"column").count(), 7, "{chart}");
    // Every figure is there without a pointer, the days without use too.
    let days = between(chart, "<details", "</details>");
    assert_eq!(row_of(days, "12"), "12 Jan 6");
    assert_eq!(row_of(days, "13"), "13 Jan 0");
    assert_eq!(row_of(days, "15"), "15 Jan, so far 1");
    assert!(!body.contains("style="), "{body}");
}

#[tokio::test]
async fn days_are_whole_and_hours_too() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    let midnight = 6 * DAY + 8 * HOUR;
    for ago in [midnight, midnight + MINUTE, 23 * HOUR, 23 * HOUR + MINUTE] {
        browser.record(1, billed(browser.row(key, ago))).await;
    }

    let week = browser.page("usage?by=key&since=7d").await;
    let day = browser.page("usage?by=key&since=24h").await;
    let project = browser.page("projects/default?since=7d").await;

    assert_eq!(row_of(&week, "one-dev"), "one-dev 3 0 - 3");
    assert_eq!(row_of(&day, "one-dev"), "one-dev 1 0 - 1");
    assert_eq!(row_of(&project, "small"), "small 3 0 -");
    let hours = between(&day, "<details><summary>", "</details>");
    assert_eq!(row_of(hours, "09:00"), "09:00 1");
    assert_eq!(row_of(hours, "08:00,"), "08:00, so far 0");
}

#[tokio::test]
async fn the_chart_shows_what_is_asked_for() {
    let browser = with_usage().await;

    let cost = browser.page("usage?by=model&since=7d&show=cost").await;
    let tokens = browser.page("usage?by=model&since=7d&show=tokens").await;
    let other = browser.page("usage?by=model&since=7d&show=nothing").await;

    let chart = between(&cost, "<section class=\"chart\"", "</section>");
    assert!(
        text(chart).contains("$3 (partial) spent in 7 days"),
        "{chart}"
    );
    assert_eq!(row_of(chart, "12"), "12 Jan $2 (partial)");
    assert!(cost.contains(">Cost over time<"), "{cost}");
    let chosen = between(chart, "aria-current", "</a>");
    assert!(chosen.contains("Cost"), "{chosen}");
    let chart = between(&tokens, "<section class=\"chart\"", "</section>");
    assert!(text(chart).contains("35,000 tokens in 7 days"), "{chart}");
    assert!(chart.contains(">30K<"), "{chart}");
    assert!(text(&other).contains("7 requests in 7 days"), "{other}");
    // Each choice keeps the others.
    let path = &browser.session.path;
    for link in [
        "usage?by=key&amp;since=7d&amp;show=cost",
        "usage?by=model&amp;since=30d&amp;show=cost",
        "usage?by=model&amp;since=7d&amp;show=tokens",
    ] {
        assert!(cost.contains(&format!("href=\"{path}{link}\"")), "{link}");
    }
}

#[tokio::test]
async fn each_row_has_a_trend() {
    let browser = with_usage().await;

    for page in ["usage?by=model&since=7d", "projects/default?since=7d"] {
        let body = browser.page(page).await;
        assert!(body.contains(">Requests over time<"), "{page}: {body}");
        for most in ["Most: 4 on 12 Jan", "Most: 2 on 12 Jan"] {
            let trend = format!("role=\"img\" aria-label=\"{most}\"");
            assert_eq!(body.matches(&trend).count(), 1, "{page}: {body}");
        }
        assert!(body.contains("Each trend has its own scale"), "{page}");
    }
}

#[tokio::test]
async fn a_chart_with_nothing_to_draw_says_why() {
    let browser = Browser::open().await;
    let empty = browser.page("usage").await;
    assert!(!empty.contains("class=\"chart\""), "{empty}");
    let key = browser.key("default", "one-dev", &[]).await;
    let row = used(browser.row(key, Duration::ZERO), 10, None);
    browser.record(1, row).await;

    let body = browser.page("usage?show=cost&since=7d").await;

    let words = "No price is set for this usage, so there is no cost to draw.";
    assert!(body.contains(words), "{body}");
    assert!(!body.contains("class=\"column"), "{body}");
    let chart = between(&body, "<section class=\"chart\"", "</section>");
    assert!(text(chart).contains("no price set in 7 days"), "{chart}");
    // The way to the other figures stays.
    assert!(body.contains("show=requests"), "{body}");
}

#[tokio::test]
async fn the_total_has_a_trend_and_little_use_is_not_none() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    for (model, tokens, ago) in [("aa", 1_000_000, DAY), ("bb", 1, Duration::ZERO)] {
        let mut row = used(browser.row(key, ago), tokens, None);
        row.model = Some(model.to_string());
        browser.record(1, row).await;
    }

    let body = browser.page("usage?by=model&since=7d&show=tokens").await;

    let total = between(&body, "<tfoot", "</tfoot>");
    assert!(
        total.contains("aria-label=\"Most: 1,000,000 on 14 Jan\""),
        "{total}"
    );
    let chart = between(&body, "<section class=\"chart\"", "</section>");
    // One bar for each of the two days, and none at the base.
    assert_eq!(chart.matches("<rect").count(), 2, "{chart}");
    assert!(chart.contains("y=\"99.0%\""), "{chart}");
    assert!(!chart.contains("y=\"100.0%\""), "{chart}");
}

#[tokio::test]
async fn only_the_most_used_rows_have_a_trend() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    for tag in 0..60 {
        let mut row = browser.row(key, Duration::ZERO);
        row.tag = Some(format!("tag-{tag}"));
        browser.record(if tag == 59 { 2 } else { 1 }, row).await;
    }

    let body = browser.page("usage?by=tag").await;

    assert!(row_of(&body, "tag-59").starts_with("tag-59 2"));
    assert_eq!(body.matches("scope=\"row\">tag-").count(), 60);
    // And one of the total.
    assert_eq!(body.matches("class=\"trend\"").count(), 51);
    assert!(
        body.contains("Only the 50 most used have a trend."),
        "{body}"
    );
}

/// A caller may send any number of tags, and the page has to stay one that a
/// browser shows.
#[tokio::test]
async fn beyond_the_most_used_ones_tags_share_a_row() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    for tag in 0..205 {
        let mut row = browser.row(key, Duration::ZERO);
        row.tag = Some(format!("tag-{tag:03}"));
        browser.record(if tag < 200 { 2 } else { 1 }, row).await;
    }

    let body = browser.page("usage?by=tag").await;

    assert_eq!(body.matches("scope=\"row\">tag-").count(), 200);
    assert!(row_of(&body, "all").starts_with("all others 5"), "{body}");
    // Also though others have fewer requests than they have together.
    let others = body.find("all others").unwrap();
    assert!(body.rfind("scope=\"row\">tag-").unwrap() < others);
    assert!(body.contains("Only the 200 most used have a row of their own."));
    assert!(row_of(&body, "Total").starts_with("Total 405"), "{body}");
}
