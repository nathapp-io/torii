//! A project's page, and the numbers beside every page.

use std::time::Duration;

use crate::browser::*;

#[tokio::test]
async fn a_project_shows_its_limits_keys_and_models() {
    let browser = Browser::open().await;
    browser.project("app-one", &["day:requests=500"]).await;
    let one = browser
        .key("app-one", "one-dev", &["day:requests=400"])
        .await;
    let two = browser.key("app-one", "one-voice", &[]).await;
    let gone = browser.key("app-one", "one-gone", &[]).await;
    browser.record(290, browser.row(one, Duration::ZERO)).await;
    browser.record(20, browser.row(two, Duration::ZERO)).await;
    browser.record(2, browser.row(gone, Duration::ZERO)).await;
    let store = &browser.ui.gateway.store;
    store.delete_key(gone).await.unwrap();
    store.set_key_enabled(two, false).await.unwrap();

    let body = browser.page("projects/app-one").await;

    let seen = text(&body);
    assert!(seen.contains("312 of 500 requests today"), "{seen}");
    assert!(seen.contains("shared by 2 keys"), "{seen}");
    assert!(seen.contains("UTC"), "{seen}");
    assert!(seen.contains("Providers: any"), "{seen}");
    assert_eq!(
        row_of(&body, "one-dev"),
        format!("one-dev #{one} any 290 290 of 400 requests today Enabled")
    );
    assert_eq!(
        row_of(&body, "one-voice"),
        format!("one-voice #{two} any 20 none Disabled")
    );
    assert!(!body.contains("one-gone"), "{body}");
    assert_eq!(row_of(&body, "small"), "small 312 0 -");
    assert!(!seen.contains("None of its keys work"), "{seen}");
}

#[tokio::test]
async fn a_disabled_project_says_that_its_keys_do_not_work() {
    let browser = Browser::open().await;
    browser.project("app-one", &[]).await;
    let store = &browser.ui.gateway.store;
    store.set_project_enabled("app-one", false).await.unwrap();

    let body = browser.page("projects/app-one").await;

    assert!(body.contains("None of its keys work."), "{body}");
    let all = browser.page("").await;
    assert!(row_of(&all, "app-one").starts_with("app-one disabled 0"));
}

#[tokio::test]
async fn a_limit_bar_uses_its_own_window() {
    let browser = Browser::open().await;
    let limits = [
        "month:tokens=1000000",
        "day:requests=2",
        "month:cost=20",
        "week:requests=10",
    ];
    browser.project("app-one", &limits).await;
    let key = browser.key("app-one", "one-dev", &[]).await;
    // The clock is on a Friday, the 15th.
    let earlier = |days| used(browser.row(key, days * DAY), 100_000, Some(1.0));
    browser.record(1, earlier(3)).await;
    browser.record(1, earlier(10)).await;
    browser.record(1, earlier(40)).await;
    browser
        .record(2, used(browser.row(key, Duration::ZERO), 1_634, Some(0.1)))
        .await;

    let body = browser.page("projects/app-one").await;

    let seen = text(&body);
    for shown in [
        "203,268 of 1,000,000 tokens this month",
        "2 of 2 requests today",
        "$2.20 of $20 this month",
        "3 of 10 requests this week",
    ] {
        assert!(seen.contains(shown), "{shown} in {seen}");
    }
    // The fullest limit, which is at its ceiling, is the side list's bar.
    assert_eq!(body.matches("class=\"fill full\"").count(), 3, "{body}");
    let menu = between(&body, "<nav aria-label=\"Projects\"", "</nav>");
    assert!(menu.contains("width=\"100.0%\""), "{menu}");
    assert!(body.contains("width=\"20.3%\""), "{body}");
    assert!(!body.contains("style="), "{body}");
}

#[tokio::test]
async fn an_unreadable_limit_or_secret_is_shown() {
    let browser = Browser::open().await;
    browser.project("app-one", &[]).await;
    browser.key("app-one", "one-dev", &[]).await;
    let gateway = &browser.ui.gateway;
    gateway.db.add_account("prov", "first", b"not sealed").await;
    let broken =
        "UPDATE projects SET limits = 'broken', providers = 'broken' WHERE name = 'app-one';
         UPDATE gateway_keys SET limits = 'broken' WHERE label = 'one-dev'";
    gateway.db.execute(broken, broken).await;

    let project = browser.page("projects/app-one").await;
    let all = browser.page("").await;
    let accounts = browser.page("accounts").await;

    let seen = text(&project);
    assert!(seen.contains("Shared limits are unreadable"), "{seen}");
    assert!(seen.contains("Providers: unreadable"), "{seen}");
    assert!(row_of(&project, "one-dev").contains("unreadable"));
    assert!(row_of(&all, "app-one").ends_with("unreadable"));
    let first = row_of(&accounts, "first");
    assert!(first.starts_with("first #1 Secret unreadable"), "{first}");
}

#[tokio::test]
async fn numbers_are_read_once_in_five_seconds() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    let request = || browser.row(key, Duration::ZERO);
    browser.record(1, request()).await;
    let clock = &browser.ui.gateway.clock;
    assert!(side(&browser.page("").await).contains("default 1"));

    browser.record(1, request()).await;
    clock.advance(Duration::from_secs(4));
    let soon = browser.page("accounts").await;
    clock.advance(Duration::from_secs(1));
    let later = browser.page("").await;

    assert!(side(&soon).contains("default 1"), "{}", side(&soon));
    assert!(side(&later).contains("default 2"), "{}", side(&later));
}

#[tokio::test]
async fn an_unknown_project_is_404_with_the_side_list() {
    let browser = Browser::open().await;
    browser.project("app-one", &[]).await;

    let unknown = ["projects/nothing", "projects/%FF", "projects/app-one%2F"];
    for page in unknown {
        let reply = browser.get(page).await;
        assert_eq!(reply.status, 404, "{page}: {}", reply.body);
        assert!(reply.body.contains("There is no such project."));
        assert!(side(&reply.body).contains("app-one"), "{}", reply.body);
    }
    assert_eq!(browser.get("projects/").await.status, 404);
}

/// A request that may be billed and said nothing of its use is in no sum.
#[tokio::test]
async fn a_limit_whose_sum_lacks_requests_says_so() {
    let browser = Browser::open().await;
    let limits = ["month:tokens=1000", "month:cost=20", "month:requests=90"];
    for name in ["whole", "lacking"] {
        browser.project(name, &limits).await;
        let key = browser.key(name, &format!("{name}-dev"), &limits).await;
        let row = used(browser.row(key, Duration::ZERO), 100, Some(3.2));
        browser.record(1, billed(row)).await;
        if name == "lacking" {
            let silent = billed(browser.row(key, Duration::ZERO));
            browser.record(1, silent).await;
        }
    }

    let (whole, lacking) = (
        browser.page("projects/whole").await,
        browser.page("projects/lacking").await,
    );
    let all = browser.page("").await;
    let note = "Partial: some requests did not say what they used or had no price set, so more \
                was used than is shown.";

    let full = [
        "100 of 1,000 tokens this month",
        "$3.20 of $20 this month",
        "1 of 90 requests this month",
    ];
    let partial = [
        "100 of 1,000 tokens this month (partial)",
        "$3.20 of $20 this month (partial)",
        "2 of 90 requests this month",
    ];
    for (body, name, expected) in [(&whole, "whole", full), (&lacking, "lacking", partial)] {
        let shared = text(between(body, "<section class=\"shared\"", "</section>"));
        let own = row_of(body, &format!("{name}-dev"));
        for shown in expected {
            assert!(shared.contains(shown), "{shown}: {shared}");
            assert!(own.contains(shown), "{shown}: {own}");
            assert!(row_of(&all, name).contains(shown), "{shown}: {all}");
        }
        let lacks = name == "lacking";
        assert_eq!(shared.contains("(partial)"), lacks, "{shared}");
        assert!(!shared.contains("requests this month (partial)"));
        assert_eq!(shared.contains(note), lacks, "{shared}");
    }
    assert!(text(&all).contains(note));
    let beside = side(&all);
    assert!(
        beside.contains("lacking 2 16% of cost this month (partial)"),
        "{beside}"
    );
    assert!(
        beside.contains("whole 1 16% of cost this month"),
        "{beside}"
    );
    assert!(
        !beside.contains("whole 1 16% of cost this month (partial)"),
        "{beside}"
    );
}

/// A key's own limits are explained below the keys, also without a shared one.
#[tokio::test]
async fn a_partial_limit_of_a_key_alone_is_explained() {
    let browser = Browser::open().await;
    let note = "Partial: some requests did not say what they used or had no price set";
    for (name, explained) in [("whole", false), ("lacking", true)] {
        browser.project(name, &[]).await;
        let label = format!("{name}-dev");
        let key = browser.key(name, &label, &["day:tokens=1000"]).await;
        let row = used(browser.row(key, Duration::ZERO), 100, Some(0.1));
        browser.record(1, billed(row)).await;
        if explained {
            let silent = billed(browser.row(key, Duration::ZERO));
            browser.record(1, silent).await;
        }
    }

    for (name, explained) in [("whole", false), ("lacking", true)] {
        let body = browser.page(&format!("projects/{name}")).await;

        assert_eq!(body.matches(note).count(), usize::from(explained), "{body}");
        let own = row_of(&body, &format!("{name}-dev"));
        assert_eq!(own.contains("tokens today (partial)"), explained, "{own}");
    }
}

#[tokio::test]
async fn a_cost_limit_never_reads_a_missing_price_as_nothing_spent() {
    let browser = Browser::open().await;
    let cases = [
        ("unused", vec![], "$0 of $20 this month"),
        (
            "unpriced",
            vec![None, None],
            "no price set, limit $20 this month",
        ),
        (
            "partly",
            vec![Some(3.2), None],
            "$3.20 of $20 this month (partial)",
        ),
        ("priced", vec![Some(3.2)], "$3.20 of $20 this month"),
    ];
    for (name, costs, _) in &cases {
        browser.project(name, &["month:cost=20"]).await;
        let label = format!("{name}-dev");
        let key = browser.key(name, &label, &["month:cost=20"]).await;
        for cost in costs {
            let row = used(browser.row(key, Duration::ZERO), 100, *cost);
            browser.record(1, row).await;
        }
    }

    let all = browser.page("").await;
    for (name, _, shown) in &cases {
        let body = browser.page(&format!("projects/{name}")).await;
        let shared = text(between(&body, "<section class=\"shared\"", "</section>"));
        assert!(shared.contains(shown), "{name}: {shared}");
        let own = row_of(&body, &format!("{name}-dev"));
        assert!(own.contains(shown), "{name}: {own}");
        let listed = row_of(&all, name);
        assert!(listed.ends_with(shown), "{name}: {listed}");
        assert_eq!(shown.ends_with("(partial)"), shared.contains("(partial)"));
    }
    // With no price there is nothing to draw, and the side list claims none.
    let unpriced = browser.page("projects/unpriced").await;
    let shared = between(&unpriced, "<section class=\"shared\"", "</section>");
    assert!(shared.contains("width=\"0.0%\""), "{shared}");
    let menu = between(&unpriced, "<nav aria-label=\"Projects\"", "</nav>");
    let entry = between(menu, "projects/unpriced\"", "</a>");
    assert!(!entry.contains("<svg"), "{entry}");
    let entry = between(menu, "projects/partly\"", "</a>");
    assert!(entry.contains("16% of cost this month"), "{entry}");
}

#[tokio::test]
async fn a_key_without_a_list_in_a_limiting_project_reaches_what_the_project_does() {
    let browser = Browser::open().await;
    let only = ["prov".to_string()];
    let store = &browser.ui.gateway.store;
    store
        .create_project("app-one", Some(&only), &[])
        .await
        .unwrap();
    let key = browser.key("app-one", "one-dev", &[]).await;

    let body = browser.page("projects/app-one").await;

    assert_eq!(
        row_of(&body, "one-dev"),
        format!("one-dev #{key} as the project 0 never used none Enabled")
    );
}

#[tokio::test]
async fn caps_of_their_own_are_shown_beside_the_limits() {
    let browser = Browser::open().await;
    browser.project("app", &[]).await;
    let one = browser.key("app", "one", &["day:requests=5"]).await;
    let two = browser.key("app", "two", &[]).await;
    browser.key("app", "three", &[]).await;
    let store = &browser.ui.gateway.store;
    store.set_key_parallel(one, Some(8)).await.unwrap();
    store.set_key_parallel(two, Some(1)).await.unwrap();
    store.set_project_parallel("app", Some(20)).await.unwrap();

    let home = browser.page("").await;
    let app = row_of(&home, "app");
    assert!(app.ends_with("at most 20 requests at a time"), "{app}");
    let body = browser.page("projects/app").await;

    let shared = text(between(&body, "<section class=\"shared\"", "</section>"));
    assert!(shared.contains("At most 20 requests at a time"), "{shared}");
    assert!(row_of(&body, "one").contains("at most 8 requests at a time"));
    // Not "none" beside it, which would read as no cap.
    let two = row_of(&body, "two");
    assert!(two.contains("at most 1 request at a time Enabled"), "{two}");
    assert!(!shared.contains("No shared limit"), "{shared}");
    assert!(!row_of(&body, "three").contains("at a time"));
}
