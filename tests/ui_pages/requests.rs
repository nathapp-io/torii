//! The page of single requests.

use std::time::Duration;

use torii::store::LedgerRow;

use crate::browser::*;

const MINUTE: Duration = Duration::from_secs(60);

fn rows(body: &str) -> usize {
    body.matches("<tr").count().saturating_sub(1)
}

#[tokio::test]
async fn the_page_lists_requests_with_all_that_is_known() {
    let browser = Browser::open().await;
    browser.project("app", &[]).await;
    let key = browser.key("app", "voice", &[]).await;
    browser
        .ui
        .gateway
        .account("prov", "main", "sk-marker")
        .await;
    browser
        .record(
            1,
            LedgerRow {
                account_id: Some(1),
                latency_ms: 2140,
                ..used(browser.row(key, MINUTE), 1200, Some(0.0042))
            },
        )
        .await;
    browser.record(1, browser.row(key, 20 * DAY / 24)).await;

    let body = browser.page("requests").await;

    let known = "07:59:00 voice in app prov main small 200 1,200 $0.0042 2.1 s";
    assert_eq!(row_of(&body, "07:59:00"), known);
    // Of another day, and nothing is known of its use.
    let other = "2027-01-14 12:00:00 voice in app prov small 200 - - 5 ms";
    assert_eq!(row_of(&body, "2027-01-14"), other);
    assert!(body.contains("data-utc=\"2027-01-15T07:59:00Z\""), "{body}");
    assert!(!body.contains("sk-marker"), "{body}");
}

#[tokio::test]
async fn the_failed_filter_is_a_link_that_works_without_a_script() {
    let browser = Browser::open().await;
    let key = browser.key("default", "voice", &[]).await;
    browser.record(1, browser.row(key, MINUTE)).await;
    let failed = |ago, status, completed| LedgerRow {
        status,
        completed,
        ..browser.row(key, ago)
    };
    browser.record(1, failed(2 * MINUTE, 404, true)).await;
    browser.record(1, failed(3 * MINUTE, 200, false)).await;

    let all = browser.page("requests").await;
    let link = format!(
        "href=\"{}requests?since=24h&amp;show=failed\"",
        browser.session.path
    );
    assert!(all.contains(&link), "{all}");
    assert_eq!(rows(&all), 3, "{all}");
    let body = browser.page("requests?since=24h&show=failed").await;

    assert_eq!(rows(&body), 2, "{body}");
    assert!(row_of(&body, "07:58:00").contains(" 404 "));
    assert!(row_of(&body, "07:57:00").contains(" 200 cut off "));
    let shown = between(&body, "<nav aria-label=\"Which requests\"", "</nav>");
    let current = between(shown, "aria-current", "</a>");
    assert!(current.contains("Failed"), "{shown}");
}

#[tokio::test]
async fn a_project_links_to_its_requests() {
    let browser = Browser::open().await;
    browser.project("app", &[]).await;
    let one = browser.key("app", "voice", &[]).await;
    let two = browser.key("default", "other", &[]).await;
    browser.record(1, browser.row(one, MINUTE)).await;
    browser.record(1, browser.row(two, 2 * MINUTE)).await;
    let path = &browser.session.path;

    let project = browser.page("projects/app").await;
    let link = format!("href=\"{path}requests?project=app\"");
    assert!(project.contains(&link), "{project}");
    let body = browser.page("requests?project=app").await;

    assert_eq!(rows(&body), 1, "{body}");
    assert!(row_of(&body, "07:59:00").starts_with("07:59:00 voice prov"));
    let back = format!("href=\"{path}projects/app\"");
    assert!(between(&body, "<main", "</main>").contains(&back), "{body}");
    // The other choices stay with the project.
    let kept = format!("href=\"{path}requests?project=app&amp;since=7d&amp;show=all\"");
    assert!(body.contains(&kept), "{body}");
    let absent = browser.get("requests?project=zz-sent").await;
    assert_eq!(absent.status, 404);
    assert!(!absent.body.contains("zz-sent"), "{}", absent.body);
}

#[tokio::test]
async fn only_the_latest_hundred_are_shown_and_the_page_says_so() {
    let browser = Browser::open().await;
    let key = browser.key("default", "voice", &[]).await;
    browser.record(100, browser.row(key, MINUTE)).await;
    let whole = browser.page("requests").await;
    assert_eq!(rows(&whole), 100);
    assert!(!whole.contains("latest 100"), "{whole}");
    browser.record(1, browser.row(key, 2 * MINUTE)).await;

    let body = browser.page("requests").await;

    assert_eq!(rows(&body), 100);
    assert!(text(&body).contains("Only the latest 100 are shown"));
    assert!(text(&body).contains("torii requests --last"));
}

#[tokio::test]
async fn an_empty_page_says_where_refused_requests_are() {
    let browser = Browser::open().await;

    let all = text(&browser.page("requests").await);
    let failed = text(&browser.page("requests?show=failed").await);

    assert!(all.contains("No request in this time."), "{all}");
    assert!(
        failed.contains("No failed request in this time."),
        "{failed}"
    );
    for seen in [all, failed] {
        assert!(seen.contains("torii refused"), "{seen}");
    }
}

#[tokio::test]
async fn text_from_a_provider_is_escaped() {
    let browser = Browser::open().await;
    let key = browser.key("default", "voice", &[]).await;
    let mut row = browser.row(key, MINUTE);
    row.model = Some("<img src=x>".to_string());
    browser.record(1, row).await;

    let body = browser.page("requests").await;

    assert!(body.contains("&lt;img src=x&gt;"), "{body}");
    assert!(!body.contains("<img"), "{body}");
}

#[tokio::test]
async fn the_page_says_when_requests_cannot_be_read() {
    let browser = Browser::open().await;
    let drop = "DROP TABLE ledger";
    browser.ui.gateway.db.execute(drop, drop).await;

    let reply = browser.get("requests").await;

    assert_eq!(reply.status, 500, "{}", reply.body);
    assert!(reply.body.contains("the gateway store failed"));
    assert!(reply.body.contains("<h1>Requests</h1>"), "{}", reply.body);
}

#[tokio::test]
async fn the_page_needs_a_session() {
    let browser = Browser::open().await;
    let target = format!("{}requests", browser.session.path);

    let signed_in = browser.page("requests").await;
    let reply = browser.ui.get(&target, None).await;

    assert!(signed_in.contains("<h1>Requests"), "{signed_in}");
    assert_eq!(reply.status, 401);
    assert!(!reply.body.contains("<h1>Requests"), "{}", reply.body);
}
