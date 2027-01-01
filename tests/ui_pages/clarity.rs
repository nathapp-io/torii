//! What a page says about limits, states and times, so that nobody has to
//! work it out from a bar.

use std::time::Duration;

use torii::pool::Outcome;

use crate::browser::*;

/// The side list's entry of the project.
fn entry<'a>(body: &'a str, name: &str) -> &'a str {
    let menu = between(body, "<nav aria-label=\"Projects\"", "</nav>");
    between(menu, &format!("projects/{name}\""), "</a>")
}

#[tokio::test]
async fn the_side_list_names_the_limit_that_its_bar_shows() {
    let browser = Browser::open().await;
    let limits = ["day:requests=500", "month:cost=20"];
    browser.project("spent", &limits).await;
    browser.project("half", &limits).await;
    browser.project("daily", &limits).await;
    for (name, count, cost) in [("spent", 3, 20.0), ("half", 1, 10.0), ("daily", 5, 0.01)] {
        let key = browser.key(name, &format!("{name}-dev"), &[]).await;
        let row = used(browser.row(key, Duration::ZERO), 10, Some(cost));
        browser.record(count, row).await;
    }

    let body = browser.page("accounts").await;

    let spent = text(&format!("<a {}", entry(&body, "spent")));
    assert_eq!(spent, "spent 3 Limit reached: cost this month");
    let half = text(&format!("<a {}", entry(&body, "half")));
    assert_eq!(half, "half 1 50% of cost this month");
    // Its bar is of the figure beside it, so that no words are needed.
    let daily = entry(&body, "daily");
    assert_eq!(text(&format!("<a {daily}")), "daily 5 / 500");
    assert!(daily.contains("fullest limit 1% used"), "{daily}");
}

#[tokio::test]
async fn a_limit_that_is_nearly_reached_is_not_full() {
    let browser = Browser::open().await;
    browser.project("app-one", &["month:tokens=100000"]).await;
    let key = browser.key("app-one", "one-dev", &[]).await;
    let row = used(browser.row(key, Duration::ZERO), 99_999, None);
    browser.record(1, row).await;

    let body = browser.page("").await;

    let shown = entry(&body, "app-one");
    assert!(shown.contains("99% of tokens this month"), "{shown}");
    assert!(!body.contains("fill full"), "{body}");
    assert!(!body.contains("imit reached"), "{body}");
}

#[tokio::test]
async fn a_disabled_project_is_marked_in_the_side_list() {
    let browser = Browser::open().await;
    browser.project("app-one", &["day:requests=5"]).await;
    let store = &browser.ui.gateway.store;
    store.set_project_enabled("app-one", false).await.unwrap();

    let body = browser.page("usage").await;

    let shown = entry(&body, "app-one");
    assert_eq!(text(&format!("<a {shown}")), "app-one 0 / 5 disabled");
    assert!(!entry(&body, "default").contains("disabled"));
}

#[tokio::test]
async fn a_reached_limit_says_what_is_refused_and_until_when() {
    let browser = Browser::open().await;
    // The clock is on Friday 2027-01-15, 08:00.
    let limits = ["day:requests=2", "week:requests=2", "month:requests=90"];
    browser.project("shared", &limits).await;
    browser.project("own", &[]).await;
    let one = browser.key("shared", "shared-dev", &[]).await;
    let two = browser.key("own", "own-dev", &["day:requests=2"]).await;
    let free = browser.key("own", "own-free", &["day:requests=3"]).await;
    for key in [one, two, free] {
        browser.record(2, browser.row(key, Duration::ZERO)).await;
    }

    let shared = browser.page("projects/shared").await;
    let own = browser.page("projects/own").await;
    let all = browser.page("").await;

    // Until the last of the reached windows ends, as `check` counts.
    let words = "Limit reached. Requests with this project's keys are refused \
                 until 2027-01-18 00:00 UTC.";
    let seen = text(&shared).replace("&#39;", "'");
    assert!(seen.contains(words), "{seen}");
    assert!(shared.contains("data-utc=\"2027-01-18T00:00:00Z\""));
    assert!(!text(&own).contains("Limit reached. "), "{own}");
    let dev = row_of(&own, "own-dev");
    let words = "Limit reached, refused until 2027-01-16 00:00 UTC";
    assert!(dev.ends_with(words), "{dev}");
    assert!(row_of(&own, "own-free").ends_with("Enabled"));
    assert!(row_of(&all, "shared").starts_with("shared limit reached 1"));
    assert!(row_of(&all, "own").starts_with("own 2"));
}

#[tokio::test]
async fn a_partial_cost_is_explained() {
    let browser = Browser::open().await;
    browser.project("partly", &["month:cost=20"]).await;
    browser.project("priced", &["month:cost=20"]).await;
    for (name, costs) in [
        ("partly", vec![Some(1.0), None]),
        ("priced", vec![Some(1.0)]),
    ] {
        let key = browser.key(name, &format!("{name}-dev"), &[]).await;
        for cost in costs {
            let row = used(browser.row(key, Duration::ZERO), 10, cost);
            browser.record(1, row).await;
        }
    }
    let words = "Partial: some requests had no price set, so more was spent than is shown.";

    // A limit may lack a request for another reason too, so its note is wider.
    let limits = "Partial: some requests did not say what they used or had no price set, so more \
                  was used than is shown.";

    for (page, explained) in [
        ("projects/partly", (1, 1)),
        ("projects/priced", (0, 0)),
        ("usage", (1, 0)),
        ("", (0, 1)),
    ] {
        let body = browser.page(page).await;
        let found = (body.matches(words).count(), body.matches(limits).count());
        assert_eq!(found, explained, "{page}: {body}");
    }
}

#[tokio::test]
async fn usage_starts_with_the_most_used_and_ends_with_a_total() {
    let browser = Browser::open().await;
    let key = browser.key("default", "one-dev", &[]).await;
    for (model, count, cost) in [("aa", 1, Some(1.0)), ("bb", 3, Some(0.5)), ("cc", 2, None)] {
        let mut row = used(browser.row(key, Duration::ZERO), 1000, cost);
        row.model = Some(model.to_string());
        browser.record(count, row).await;
    }
    let mut row = browser.row(key, Duration::ZERO);
    row.model = None;
    browser.record(1, row).await;

    for page in ["projects/default", "usage?by=model"] {
        let body = browser.page(page).await;
        let at = |name: &str| body.find(&format!(">{name}<")).expect(name);
        assert!(at("bb") < at("cc") && at("cc") < at("aa"), "{body}");
        assert!(row_of(&body, "bb").starts_with("bb 3 3,000 $1.50"));
        let total = row_of(&body, "Total");
        assert!(
            total.starts_with("Total 7 6,000 $2.50 (partial)"),
            "{total}"
        );
        assert!(at("no model") > at("aa") || at("no model") > at("cc"));
    }
    // The total of one row is that row.
    let body = browser.page("usage?by=project").await;
    assert!(!body.contains(">Total<"), "{body}");
}

#[tokio::test]
async fn a_page_that_is_not_there_leads_back() {
    let browser = Browser::open().await;

    let reply = browser.get("nothing-here").await;

    assert_eq!(reply.status, 404);
    assert!(reply.body.contains("<h1>Not found</h1>"), "{}", reply.body);
    let link = format!("href=\"{}\"", browser.session.path);
    assert!(reply.body.contains(&link), "{}", reply.body);
}

#[tokio::test]
async fn figures_say_when_they_were_read() {
    let browser = Browser::open().await;

    for page in ["", "projects/default", "accounts", "usage"] {
        let body = browser.page(page).await;
        assert!(text(&body).contains("Figures as of 08:00 UTC"), "{page}");
        assert!(body.contains("data-utc=\"2027-01-15T08:00:00Z\""), "{page}");
        assert!(body.contains("href=\"\">Refresh</a>"), "{page}: {body}");
    }
    let form = browser.page("new-project").await;
    assert!(!form.contains("Figures as of"), "{form}");
}

#[tokio::test]
async fn a_rest_carries_its_time_for_the_script() {
    let browser = Browser::open().await;
    let gateway = &browser.ui.gateway;
    gateway.account("prov", "spent", "secret").await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    let quota = Outcome::Quota {
        retry_after: Some(Duration::from_secs(3600)),
    };
    gateway.pool.report(gateway.pool.taken(id), &quota).unwrap();

    let body = browser.page("accounts").await;

    let state = between(&body, "class=\"state resting\"", ">");
    assert!(
        state.contains("data-utc=\"2027-01-15T09:00:00Z\""),
        "{state}"
    );
}

#[tokio::test]
async fn the_pages_come_before_the_projects_and_sign_out_last() {
    let browser = Browser::open().await;

    let body = browser.page("").await;

    let side = between(&body, "<header class=\"side\">", "</header>");
    let at = |part: &str| side.find(part).expect(part);
    assert!(at("aria-label=\"Pages\"") < at("aria-label=\"Projects\""));
    assert!(at("New project") < at("Sign out"), "{side}");
}
