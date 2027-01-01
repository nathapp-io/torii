//! The side list, all projects and the usage.

use std::time::Duration;

use torii::store::LedgerRow;

use crate::browser::*;

const PAGES: [&str; 6] = [
    "",
    "projects/app-one",
    "accounts",
    "usage",
    "requests",
    "health",
];

#[tokio::test]
async fn every_page_has_the_side_list() {
    let browser = Browser::open().await;
    browser.project("app-one", &["day:requests=500"]).await;
    browser.project("app-two", &[]).await;
    let one = browser.key("app-one", "one-dev", &[]).await;
    let two = browser.key("app-two", "two-dev", &[]).await;
    browser.record(3, browser.row(one, Duration::ZERO)).await;
    browser.record(2, browser.row(two, Duration::ZERO)).await;

    for page in PAGES {
        let body = browser.page(page).await;
        let list = side(&body);
        assert!(list.contains("app-one 3 / 500"), "{page}: {list}");
        assert!(list.contains("app-two 2"), "{page}: {list}");
        assert!(list.contains("default 0"), "{page}: {list}");
        let others = between(&body, "<header class=\"side\">", "</header>");
        for entry in ["All projects", "Accounts", "Usage", "Requests", "Sign out"] {
            assert!(text(others).contains(entry), "{page}: {others}");
        }
        let path = &browser.session.path;
        assert!(others.contains(&format!("action=\"{path}sign-out\"")));
        assert!(others.contains(&format!("href=\"{path}accounts\"")));
        assert!(body.contains(&format!("href=\"{path}projects/app-two\"")));
        assert_eq!(body.matches("<h1").count(), 1, "{page}");
        assert!(body.contains("href=\"#content\""), "{page}");
        // Beside the page it is a landmark, so that nothing is outside one.
        assert!(body.contains("<header class=\"side\">"), "{page}: {body}");
    }
}

#[tokio::test]
async fn the_current_entry_is_marked() {
    let browser = Browser::open().await;
    let path = &browser.session.path;
    let entries = [
        ("", format!("href=\"{path}\"")),
        (
            "projects/default",
            format!("href=\"{path}projects/default\""),
        ),
        ("accounts", format!("href=\"{path}accounts\"")),
        ("usage", format!("href=\"{path}usage\"")),
        ("requests", format!("href=\"{path}requests\"")),
    ];

    for (page, href) in entries {
        let body = browser.page(page).await;
        let menu = between(&body, "<details class=\"menu\"", "</details>");
        let marked: Vec<&str> = menu
            .split("<a ")
            .filter(|a| {
                a.split('>')
                    .next()
                    .unwrap()
                    .contains("aria-current=\"page\"")
            })
            .collect();
        assert_eq!(marked.len(), 1, "{page}: {menu}");
        assert!(marked[0].contains(&href), "{page}: {marked:?}");
    }
}

#[tokio::test]
async fn all_projects_lists_keys_use_and_shared_limits() {
    let browser = Browser::open().await;
    browser.project("app-one", &["day:requests=500"]).await;
    let key = browser.key("app-one", "one-dev", &[]).await;
    browser.key("app-one", "one-ci", &[]).await;
    browser.record(3, browser.row(key, Duration::ZERO)).await;

    let body = browser.page("").await;

    let one = row_of(&body, "app-one");
    assert_eq!(one, "app-one 2 3 3 of 500 requests today");
    assert_eq!(row_of(&body, "default"), "default 0 0 none");
}

#[tokio::test]
async fn text_from_outside_is_escaped() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    let mut row = browser.row(key, Duration::ZERO);
    row.model = Some("<script>x</script>".to_string());
    row.tag = Some("\"><img src=x>".to_string());
    browser.record(1, row).await;

    let model = "&lt;script&gt;x&lt;/script&gt;";
    let tag = "&quot;&gt;&lt;img src=x&gt;";
    let pages = [
        ("projects/default", model),
        ("usage?by=model", model),
        ("usage?by=tag", tag),
    ];
    for (page, escaped) in pages {
        let body = browser.page(page).await;
        assert!(body.contains(escaped), "{page}: {body}");
        // The one script is torii's own.
        assert_eq!(body.matches("<script").count(), 1, "{page}: {body}");
        assert!(!body.contains("<script>"), "{page}: {body}");
        assert!(!body.contains("<img"), "{page}: {body}");
    }
}

#[tokio::test]
async fn a_missing_price_is_never_zero() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    let now = || browser.row(key, Duration::ZERO);
    let of = |model: &str, mut row: torii::store::LedgerRow| {
        row.model = Some(model.to_string());
        row
    };
    browser
        .record(1, of("unpriced", used(now(), 1000, None)))
        .await;
    browser
        .record(1, of("partly", used(now(), 10, Some(1.5))))
        .await;
    browser.record(1, of("partly", used(now(), 10, None))).await;
    browser.record(1, of("uncounted", now())).await;

    for page in ["projects/default", "usage?by=model"] {
        let body = browser.page(page).await;
        let unpriced = row_of(&body, "unpriced");
        assert!(
            unpriced.starts_with("unpriced 1 1,000 no price set"),
            "{unpriced}"
        );
        let partly = row_of(&body, "partly");
        assert!(
            partly.starts_with("partly 2 20 $1.50 (partial)"),
            "{partly}"
        );
        let uncounted = row_of(&body, "uncounted");
        assert!(uncounted.starts_with("uncounted 1 0 -"), "{uncounted}");
    }
}

#[tokio::test]
async fn usage_is_grouped_and_covers_the_range_asked_for() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    browser
        .record(1, billed(browser.row(key, Duration::ZERO)))
        .await;
    browser.record(2, billed(browser.row(key, 3 * DAY))).await;
    browser.record(4, billed(browser.row(key, 20 * DAY))).await;

    // What is not in the lists is shown as the default.
    let defaults = ["usage", "usage?by=nothing&since=1h"];
    for page in defaults {
        let body = browser.page(page).await;
        assert_eq!(row_of(&body, "default"), "default 1 0 - 1", "{page}");
    }
    let week = browser.page("usage?since=7d&by=key").await;
    assert_eq!(row_of(&week, "one-dev"), "one-dev 3 0 - 3");
    let month = browser.page("usage?since=30d&by=provider").await;
    assert_eq!(row_of(&month, "prov"), "prov 7 0 - 7");
    let account = browser.page("usage?by=account").await;
    assert_eq!(row_of(&account, "no"), "no account 1 0 - 1");
    let ranged = between(&month, "<nav aria-label=\"Time range\"", "</nav>");
    let current = between(ranged, "aria-current", "</a>");
    assert!(current.contains("30 days"), "{ranged}");
}

#[tokio::test]
async fn a_query_that_cannot_be_read_is_refused() {
    let browser = Browser::open().await;

    for page in [
        "usage?by=key&by=zz-sent",
        "projects/default?since=7d&since=24h",
    ] {
        let reply = browser.get(page).await;
        assert_eq!(reply.status, 400, "{page}");
        assert!(reply.body.contains("That form could not be read."));
        assert!(!reply.body.contains("zz-sent"), "{}", reply.body);
    }
}

#[tokio::test]
async fn a_new_install_has_words_for_empty_lists() {
    let browser = Browser::open().await;

    let all = browser.page("").await;
    let words = "No key yet. Open a project and choose <strong>New key</strong>.";
    assert!(all.contains(words), "{all}");
    let project = browser.page("projects/default").await;
    assert!(project.contains("No key in this project yet."), "{project}");
    let words = "Make one with <strong>New key</strong>.";
    assert!(project.contains(words), "{project}");
    // The buttons are there, so no command is offered instead.
    for page in [&all, &project] {
        assert!(!page.contains("torii key create"), "{page}");
    }
    assert!(project.contains("No usage in this time."), "{project}");
    assert!(project.contains("No shared limit"), "{project}");
    let accounts = browser.page("accounts").await;
    // The two of the config, and the built-in one with its command.
    assert_eq!(accounts.matches("No account yet.").count(), 3, "{accounts}");
    let command = "torii account login openai-codex";
    assert!(accounts.contains(command), "{accounts}");
    let usage = browser.page("usage").await;
    assert!(usage.contains("No usage in this time."), "{usage}");
}

/// The setting that stops a key counts the same requests.
#[tokio::test]
async fn usage_names_the_requests_that_reported_none() {
    let browser = Browser::open().await;
    let key = browser.key("default", "voice", &[]).await;
    let speech = LedgerRow {
        wire: torii::wire::Wire::Opaque,
        ..billed(browser.row(key, Duration::ZERO))
    };
    let free = browser.row(key, Duration::ZERO);
    browser.record(1, speech).await;
    browser.record(2, free).await;

    let body = browser.page("usage?by=key").await;

    assert!(body.contains(">No usage reported</th>"), "{body}");
    assert!(
        row_of(&body, "voice").ends_with(" 1"),
        "{}",
        row_of(&body, "voice")
    );
    let meaning = "may cost money but did not say how many tokens they used. \
                   Token limits miss them, and so do cost limits unless the reply named its cost.";
    assert!(text(&body).contains(meaning), "{body}");
    assert!(!body.contains("Unknown usage"));
}
