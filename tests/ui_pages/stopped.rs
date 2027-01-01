//! Stopped states, their precedence and bounded, best-effort usage reads.
use std::time::Duration;

use torii::clock::Clock;

use crate::browser::*;

const STOP: &str = "Stopped, refused until 2027-01-16 00:00 UTC: a request reported no usage";
const SETTING: &str = "Stops after a request that its limits cannot count.";
const MISSING: &str = "Usage could not be read, so stopped keys are not shown.";

async fn watched(browser: &Browser, project: &str, label: &str, rules: &[&str]) -> i64 {
    let key = browser.key(project, label, rules).await;
    browser
        .ui
        .gateway
        .store
        .set_key_uncounted(key, Some(browser.ui.gateway.clock.now()))
        .await
        .unwrap();
    key
}

async fn stop(browser: &Browser, key: i64) {
    let mut row = browser.row(key, Duration::ZERO);
    row.billable = true;
    browser.record(1, row).await;
}

#[tokio::test]
async fn project_shows_stopped_keys_and_their_recovery_command() {
    let browser = Browser::open().await;
    let key = watched(&browser, "default", "dev", &["day:tokens=1000"]).await;
    let before = browser.page("projects/default").await;
    assert!(text(&before).contains(SETTING));
    stop(&browser, key).await;
    let body = browser.page("projects/default").await;
    assert!(row_of(&body, "dev").contains(STOP), "{body}");
    let words = format!(
        "Accept this use and let the key go on: torii key uncounted {key} refuse Copy \
         To allow such use from now on: torii key uncounted {key} allow Copy"
    );
    assert!(text(&body).contains(&words), "{body}");
    // Shown by the script, where copying can work.
    let copy = format!("data-copy=\"torii key uncounted {key} refuse\" hidden");
    assert!(body.contains(&copy), "{body}");
    assert!(!text(&body).contains(SETTING));
    browser
        .ui
        .gateway
        .store
        .set_project_enabled("default", false)
        .await
        .unwrap();
    let body = browser.page("projects/default").await;
    let row = row_of(&body, "dev");
    assert!(
        row.ends_with("Stopped: a request reported no usage"),
        "{row}"
    );
    assert!(!body.contains(&format!("torii key uncounted {key} refuse")));
}

#[tokio::test]
async fn stopped_project_shows_notice_and_recovery_and_key_uses_own_window() {
    let browser = Browser::open().await;
    browser.project("app", &["month:tokens=9000"]).await;
    let store = &browser.ui.gateway.store;
    store
        .set_project_uncounted("app", Some(browser.ui.gateway.clock.now()))
        .await
        .unwrap();
    let key = watched(&browser, "app", "dev", &["day:tokens=1000"]).await;
    let before = browser.page("projects/app").await;
    assert!(text(&before).contains(SETTING));
    stop(&browser, key).await;
    let body = browser.page("projects/app").await;
    let seen = text(&body);
    let why =
        "Requests are stopped. A request reported no usage, so a shared limit cannot count it.";
    assert!(seen.contains(why), "{seen}");
    assert!(
        seen.contains("This project's keys are refused until 2027-02-01 00:00 UTC."),
        "{seen}"
    );
    let words = "Accept this use and let the project's keys go on: \
                 torii project uncounted app refuse Copy \
                 To allow such use from now on: torii project uncounted app allow Copy";
    assert!(seen.replace("&#39;", "'").contains(words), "{seen}");
    assert!(row_of(&body, "dev").contains(STOP));
    let home = browser.page("").await;
    let items = text(between(&home, "Needs attention", "</section>"));
    assert!(
        items.contains("Project app Stopped, refused until 2027-02-01 00:00 UTC"),
        "{items}"
    );
    assert!(items.contains(&format!("Key dev in app {STOP}")), "{items}");
    assert!(home.contains(&format!("href=\"{}projects/app\"", browser.session.path)));
}

#[tokio::test]
async fn reached_and_unreadable_limits_take_precedence_and_disabled_keys_are_not_attention() {
    let browser = Browser::open().await;
    browser.project("off", &[]).await;
    let reached = watched(
        &browser,
        "default",
        "reached",
        &["day:requests=1", "day:tokens=1000"],
    )
    .await;
    let broken = watched(&browser, "default", "broken", &["day:tokens=1000"]).await;
    let disabled = watched(&browser, "default", "disabled", &["day:tokens=1000"]).await;
    let off = watched(&browser, "off", "off-dev", &["day:tokens=1000"]).await;
    for key in [reached, broken, disabled, off] {
        stop(&browser, key).await;
    }
    let store = &browser.ui.gateway.store;
    store.set_key_enabled(disabled, false).await.unwrap();
    store.set_project_enabled("off", false).await.unwrap();
    let damage = format!("UPDATE gateway_keys SET limits = 'broken' WHERE id = {broken}");
    browser.ui.gateway.db.execute(&damage, &damage).await;
    let body = browser.page("projects/default").await;
    assert!(row_of(&body, "reached").contains("Limit reached, refused until"));
    assert!(row_of(&body, "broken").ends_with("Limits unreadable, requests fail"));
    assert!(row_of(&body, "disabled").ends_with("Disabled"));
    let home = browser.page("").await;
    let items = text(between(&home, "Needs attention", "</section>"));
    assert_eq!(items.matches("Key reached in default").count(), 1);
    assert!(items.contains("Key broken in default Its limits cannot be read"));
    assert!(!items.contains("Stopped"), "{items}");
    assert!(!items.contains("Key disabled"));
    assert!(!items.contains("Key off-dev"));
}

#[tokio::test]
async fn unreadable_ledger_shows_notice_on_both_pages_but_not_accounts() {
    let browser = Browser::open().await;
    watched(&browser, "default", "dev", &["day:tokens=1000"]).await;
    let drop = "DROP TABLE ledger";
    browser.ui.gateway.db.execute(drop, drop).await;
    for path in ["", "projects/default"] {
        let body = browser.page(path).await;
        assert!(text(&body).contains(MISSING), "{path}: {body}");
    }
    assert!(!browser.page("accounts").await.contains(MISSING));
}

#[tokio::test]
async fn use_that_could_not_be_counted_is_unknown_and_not_nothing() {
    let browser = Browser::open().await;
    let limits = ["month:cost=5", "day:tokens=1000"];
    browser.project("app", &limits).await;
    let key = browser.key("app", "voice", &limits).await;
    // A request made with it is enough: the setting plays no part.
    stop(&browser, key).await;

    let page = browser.page("projects/app").await;
    let home = browser.page("").await;

    let shared = between(&page, "<section class=\"shared\"", "</section>");
    let (shown, own, listed) = (text(shared), row_of(&page, "voice"), row_of(&home, "app"));
    for figure in ["unknown of $5 this month", "unknown of 1,000 tokens today"] {
        for place in [&shown, &own, &listed] {
            assert!(place.contains(figure), "{figure}: {place}");
        }
    }
    let main = between(&page, "<main", "Usage by model");
    assert!(!main.contains("class=\"bar\""), "{main}");
}

#[tokio::test]
async fn a_free_request_still_reads_as_nothing_spent() {
    let browser = Browser::open().await;
    browser.project("app", &["month:cost=5"]).await;
    let key = browser.key("app", "dev", &[]).await;
    let row = used(browser.row(key, Duration::ZERO), 10, Some(0.0));
    browser.record(1, row).await;
    // One that could not be counted beside it does not hide what is known, and
    // is not hidden by it.
    stop(&browser, key).await;

    let home = browser.page("").await;

    assert!(row_of(&home, "app").ends_with("$0 of $5 this month (partial)"));
}

/// The two have different cures: a price in the config, or the setting.
#[tokio::test]
async fn a_missing_price_is_named_as_the_reason() {
    let browser = Browser::open().await;
    let key = watched(&browser, "default", "dev", &["day:cost=5"]).await;
    let mut row = used(browser.row(key, Duration::ZERO), 1200, None);
    row.billable = true;
    browser.record(1, row).await;

    let body = browser.page("projects/default").await;

    let why = "a request's model had no price";
    let row = row_of(&body, "dev").replace("&#39;", "'");
    assert!(row.contains(why), "{row}");
}

/// What the script writes there is read out; the button has a name of its own.
#[tokio::test]
async fn each_copy_button_has_a_place_for_what_came_of_it() {
    let browser = Browser::open().await;
    let key = watched(&browser, "default", "dev", &["day:tokens=1000"]).await;
    stop(&browser, key).await;

    let body = browser.page("projects/default").await;

    let after = "Copy</button><span class=\"hidden\" role=\"status\"></span>";
    assert_eq!(body.matches("data-copy=").count(), 2);
    assert_eq!(body.matches(after).count(), 2, "{body}");
}
