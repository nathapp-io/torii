//! The pages while the database does not do its part, which only what is in
//! the library can bring about.

use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use axum::body::{Body, to_bytes};
use axum::extract::{FromRef, Request};
use axum::http::StatusCode;
use axum::http::header::{COOKIE, HOST, ORIGIN};
use tempfile::TempDir;
use tower::ServiceExt;

use super::*;
use crate::clock::{Clock, ManualClock};
use crate::config::Config;
use crate::limits::{Metric, Window};
use crate::live::Live;
use crate::pool::Pool;
use crate::sealer::Sealer;
use crate::secret::MasterKey;
use crate::store::{LedgerRow, Scope};
use crate::testdb::TestDb;
use crate::usage::Usage;
use crate::wire::Wire;
use crate::{AppState, http_client};

struct Pages {
    router: Router,
    gateway: Gateway,
    clock: Arc<ManualClock>,
    path: String,
    cookie: String,
    db: TestDb,
    _home: TempDir,
}

impl Pages {
    /// The UI of a gateway with one request of one key, and a signed-in
    /// session.
    async fn new() -> Pages {
        let home = TempDir::new().unwrap();
        let db = TestDb::new(home.path()).await;
        let store = db.store().await;
        let start = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let clock = Arc::new(ManualClock::new(start));
        let (key, _) = store.create_key("one-dev", None).await.unwrap();
        store.record(row(key.id, clock.now()));
        assert!(store.flush(Duration::from_secs(30)).await);
        let master = MasterKey::load_or_create(&home.path().join("master.key"));
        let live = Arc::new(Live::new(
            Config::parse("[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n").unwrap(),
            home.path().join("config.toml"),
        ));
        let state = AppState {
            config: live.current(),
            arrival: Default::default(),
            pool: Arc::new(Pool::new(store.clone(), clock.clone())),
            store,
            master: Arc::new(Sealer::new(master.unwrap(), false)),
            master_check: None,
            clock: clock.clone(),
            http: http_client().unwrap(),
            slowdown: Arc::default(),
            retries: Default::default(),
            load: Arc::default(),
            refusals: Arc::default(),
            attempts: Arc::default(),
            requests: Arc::default(),
            alerts: Arc::default(),
            chatgpt: Arc::default(),
        };
        let gateway = Gateway::new(state, live);
        let sessions = Arc::new(Sessions::new(clock.clone()));
        let new = sessions.sign_in(&sessions.new_code()).unwrap();
        Pages {
            router: app(gateway.clone(), sessions),
            gateway,
            clock,
            path: format!("/s/{}/", new.path),
            cookie: format!("{COOKIE_NAME}={}", new.secret),
            db,
            _home: home,
        }
    }

    fn state(&self) -> AppState {
        AppState::from_ref(&self.gateway)
    }

    async fn get(&self, page: &str) -> (StatusCode, String) {
        let request = Request::get(format!("{}{page}", self.path))
            .header(HOST, "127.0.0.1")
            .header(COOKIE, &self.cookie)
            .body(Body::empty())
            .unwrap();
        let reply = self.router.clone().oneshot(request).await.unwrap();
        let status = reply.status();
        let body = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// Sends the form of `shown` to `page`, as a browser would.
    async fn post(&self, page: &str, shown: &str) -> (StatusCode, String) {
        self.post_with(page, shown, "").await
    }

    /// `post` with `fields` filled in, already encoded.
    async fn post_with(&self, page: &str, shown: &str, fields: &str) -> (StatusCode, String) {
        let held = |name: &str| {
            let (_, rest) = shown.split_once(&format!("name=\"{name}\" value=\""))?;
            rest.split('"').next()
        };
        let token = held("token").unwrap();
        let seen = held("seen").unwrap_or_default();
        let request = Request::post(format!("{}{page}", self.path))
            .header(HOST, "127.0.0.1")
            .header(ORIGIN, "http://127.0.0.1")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(COOKIE, &self.cookie)
            .body(Body::from(format!("token={token}&seen={seen}&{fields}")))
            .unwrap();
        let reply = self.router.clone().oneshot(request).await.unwrap();
        let status = reply.status();
        let body = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }
}

fn row(key_id: i64, at: std::time::SystemTime) -> LedgerRow {
    LedgerRow {
        at,
        key_id,
        project_id: 1,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::AnthropicMessages,
        model: Some("small".to_string()),
        status: 200,
        latency_ms: 5,
        completed: true,
        usage: Usage::default(),
        cost_usd: None,
        billable: false,
        provider_request_id: None,
    }
}

/// The count beside the project in the side list.
fn count_of_default(body: &str) -> &str {
    let (_, rest) = body.split_once("<span class=\"count\">").unwrap();
    rest.split('<').next().unwrap()
}

#[tokio::test]
async fn project_limit_sums_rounded_charges_across_keys() {
    let pages = Pages::new().await;
    let state = pages.state();
    let store = &state.store;
    let project = store.create_project("app", None, &[]).await.unwrap();
    for (label, cost) in [("first", 0.10), ("second", 0.70)] {
        let (key, _) = store.create_key_in("app", label, None, &[]).await.unwrap();
        for charge in [cost, 0.4e-12, 0.4e-12] {
            store.record(LedgerRow {
                project_id: project.id,
                cost_usd: Some(charge),
                ..row(key.id, pages.clock.now())
            });
        }
    }
    let numbers = numbers::Numbers::read(&state, vec![Window::Day])
        .await
        .unwrap_or_else(|_| panic!("could not read project usage"));
    let used = numbers.used(Scope::Project(project.id), Window::Day, Metric::CostUsd);
    assert_eq!(used, Some(0.80));
    let report = store.use_by_key(UNIX_EPOCH).await.unwrap();
    assert!(
        report
            .iter()
            .find(|key| key.project_id == project.id)
            .unwrap()
            .totals
            .cost_usd
            > 0.10
    );
}

#[tokio::test]
async fn pages_work_when_reports_do_not() {
    let pages = Pages::new().await;
    let store = pages.state().store;
    store
        .add_account("prov", "first", b"not sealed")
        .await
        .unwrap();
    let held = pages.state().store.hold_reports().await;

    let asked = Instant::now();
    let (all, project, accounts) = tokio::join!(
        pages.get(""),
        pages.get("projects/default"),
        pages.get("accounts"),
    );
    let took = asked.elapsed();

    for (status, body) in [&all, &project, &accounts] {
        assert_eq!(*status, StatusCode::OK, "{body}");
        assert_eq!(count_of_default(body), "-", "{body}");
    }
    // The row of the table, not the entry that the side list always has.
    let row = format!(
        "<th scope=\"row\"><a class=\"row-link\" href=\"{}projects/default\">",
        pages.path
    );
    assert!(all.1.contains(&row), "{}", all.1);
    assert!(project.1.contains("one-dev"), "{}", project.1);
    for (_, body) in [&project, &accounts] {
        assert!(body.contains("Usage could not be read in time."), "{body}");
    }
    // The account is listed all the same, its use unknown.
    for column in ["Requests today", "Tokens today"] {
        let cell = format!("data-label=\"{column}\"><div>-</div>");
        assert!(accounts.1.contains(&cell), "{}", accounts.1);
    }
    assert!(took < Duration::from_secs(3), "{took:?}");
    // The read that the pages gave up on goes on, and serves the next one.
    drop(held);
    let (_, after) = pages.get("").await;
    assert_eq!(count_of_default(&after), "1", "{after}");
}

#[tokio::test]
async fn one_read_serves_every_page_that_asks_while_it_is_under_way() {
    let pages = Pages::new().await;
    let state = pages.state();
    let cache = numbers::Cache::default();
    let held = state.store.hold_reports().await;

    let first = cache.ask(&state, vec![Window::Day]);
    // However long it takes: a slow database is not asked again.
    pages.clock.advance(Duration::from_secs(60));
    let second = cache.ask(&state, vec![Window::Day]);
    assert!(first.same_channel(&second));
    // A window it does not read needs a read of its own.
    let wider = cache.ask(&state, vec![Window::Day, Window::Month]);
    assert!(!first.same_channel(&wider));
    drop(held);
}

#[tokio::test]
async fn a_failed_read_is_kept_no_longer_than_a_good_one() {
    let pages = Pages::new().await;
    let state = pages.state();
    let cache = numbers::Cache::default();
    let drop_ledger = "DROP TABLE ledger";
    pages.db.execute(drop_ledger, drop_ledger).await;
    let used = |numbers: Arc<numbers::Numbers>| {
        numbers.used(Scope::Project(1), Window::Day, Metric::Requests)
    };

    assert_eq!(used(cache.numbers(&state, vec![Window::Day]).await), None);
    let first = cache.ask(&state, vec![Window::Day]);
    pages.clock.advance(Duration::from_secs(4));
    assert!(first.same_channel(&cache.ask(&state, vec![Window::Day])));
    pages.clock.advance(Duration::from_secs(1));
    assert!(!first.same_channel(&cache.ask(&state, vec![Window::Day])));
}

#[tokio::test]
async fn a_report_that_fails_is_said_on_the_page() {
    let pages = Pages::new().await;
    let drop_ledger = "DROP TABLE ledger";
    pages.db.execute(drop_ledger, drop_ledger).await;

    let (status, usage) = pages.get("usage").await;
    let (project_status, project) = pages.get("projects/default").await;
    let (accounts_status, accounts) = pages.get("accounts").await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(usage.contains("the gateway store failed"), "{usage}");
    assert_eq!(count_of_default(&usage), "-", "{usage}");
    assert_eq!(project_status, StatusCode::OK);
    assert!(project.contains("the gateway store failed"), "{project}");
    assert_eq!(accounts_status, StatusCode::OK);
    assert!(accounts.contains("Usage could not be read"), "{accounts}");
}

#[tokio::test]
async fn a_listing_that_fails_leaves_a_page_that_says_so() {
    let pages = Pages::new().await;
    let rename = "ALTER TABLE projects RENAME TO gone";
    pages.db.execute(rename, rename).await;

    for page in ["", "projects/default", "accounts", "usage"] {
        let (status, body) = pages.get(page).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{page}");
        assert!(body.contains("Not shown"), "{body}");
        assert!(body.contains("the gateway store failed"), "{body}");
    }
}

#[tokio::test]
async fn accounts_that_cannot_be_listed_are_said_on_their_page() {
    let pages = Pages::new().await;
    let rename = "ALTER TABLE accounts RENAME TO gone";
    pages.db.execute(rename, rename).await;

    let (status, body) = pages.get("accounts").await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("the gateway store failed"), "{body}");
    assert!(body.contains("projects/default"), "{body}");
}

#[tokio::test]
async fn a_change_that_the_store_fails_is_not_said_to_be_done_or_not() {
    let pages = Pages::new().await;
    let sqlite = "CREATE TRIGGER refuse BEFORE UPDATE ON gateway_keys
         BEGIN SELECT RAISE(ABORT, 'zz-inner'); END";
    let postgres = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'zz-inner'; END $$;
         CREATE TRIGGER refuse BEFORE UPDATE ON gateway_keys
         FOR EACH ROW EXECUTE FUNCTION refuse()";
    pages.db.execute(sqlite, postgres).await;
    let (_, question) = pages.get("keys/1/disable").await;

    let (status, body) = pages.post("keys/1/disable", &question).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let said = "torii could not finish this. Check the page before you try again.";
    assert!(body.contains(said), "{body}");
    assert!(!body.contains("zz-inner"), "{body}");
}

/// A failed limit write must roll the label back too, so the form remains current.
#[tokio::test]
async fn a_key_edit_can_be_retried_after_a_limit_write_fails() {
    let pages = Pages::new().await;
    let sqlite = "CREATE TRIGGER refuse BEFORE UPDATE OF limits ON gateway_keys
         BEGIN SELECT RAISE(ABORT, 'zz-inner'); END";
    let postgres = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'zz-inner'; END $$;
         CREATE TRIGGER refuse BEFORE UPDATE OF limits ON gateway_keys
         FOR EACH ROW EXECUTE FUNCTION refuse()";
    pages.db.execute(sqlite, postgres).await;
    let (_, form) = pages.get("keys/1/edit").await;
    let fields = "label=renamed&providers=all&day.requests=5";

    let (status, body) = pages.post_with("keys/1/edit", &form, fields).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let said = "torii could not finish this. Check the page before you try again.";
    assert!(body.contains(said), "{body}");
    assert!(!body.contains("is saved"), "{body}");
    assert!(!body.contains("zz-inner"));
    pages
        .db
        .execute("DROP TRIGGER refuse", "DROP TRIGGER refuse ON gateway_keys")
        .await;
    let (status, _) = pages.post_with("keys/1/edit", &body, fields).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
}

/// No part was saved. Keep the form at the existing name with its edits.
#[tokio::test]
async fn a_rename_whose_limits_fail_keeps_the_original_project() {
    let pages = Pages::new().await;
    pages
        .state()
        .store
        .create_project("app-one", None, &[])
        .await
        .unwrap();
    let sqlite = "CREATE TRIGGER refuse BEFORE UPDATE OF limits ON projects
         BEGIN SELECT RAISE(ABORT, 'zz-inner'); END";
    let postgres = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'zz-inner'; END $$;
         CREATE TRIGGER refuse BEFORE UPDATE OF limits ON projects
         FOR EACH ROW EXECUTE FUNCTION refuse()";
    pages.db.execute(sqlite, postgres).await;
    let edit = "projects/app-one/edit";
    let (_, form) = pages.get(edit).await;
    let (_, rest) = form.split_once("name=\"project_id\" value=\"").unwrap();
    let id = rest.split('"').next().unwrap();
    let fields = format!("project_id={id}&name=app-two&providers=all&day.requests=5");

    let (status, body) = pages.post_with(edit, &form, &fields).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(body.contains("torii could not finish this."), "{body}");
    assert!(!body.contains("zz-inner"));
    assert!(body.contains("projects/app-one/edit\""), "{body}");
    assert!(body.contains("name=\"name\" value=\"app-two\""));
    assert!(body.contains("name=\"day.requests\" value=\"5\""));
    assert_eq!(pages.get(edit).await.0, StatusCode::OK);
    assert_eq!(
        pages.get("projects/app-two/edit").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn the_first_page_says_when_it_cannot_tell_what_is_refused() {
    let pages = Pages::new().await;
    let words = "Usage could not be read, so reached limits are not shown.";
    let (_, before) = pages.get("").await;
    assert!(!before.contains(words), "{before}");
    let drop_ledger = "DROP TABLE ledger";
    pages.db.execute(drop_ledger, drop_ledger).await;
    pages.clock.advance(Duration::from_secs(5));

    let (status, body) = pages.get("").await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(words), "{body}");
}

/// The page with a key is the only place it is ever shown, so it waits for
/// nothing that it can do without.
#[tokio::test]
async fn a_new_key_is_shown_without_waiting_for_the_numbers() {
    let pages = Pages::new().await;
    let replace = "keys/1/replace";
    // Asking the question reads the numbers, which are then at hand.
    let (_, question) = pages.get(replace).await;
    let held = pages.state().store.hold_reports().await;

    let (status, cached) = pages.post(replace, &question).await;

    assert_eq!(status, StatusCode::OK, "{cached}");
    assert!(cached.contains("Store this key now"), "{cached}");
    assert_eq!(count_of_default(&cached), "1", "{cached}");

    // Too old to be shown, and the database does not answer.
    drop(held);
    let (_, question) = pages.get(replace).await;
    pages.clock.advance(Duration::from_secs(5));
    let held = pages.state().store.hold_reports().await;
    let asked = Instant::now();

    let (status, without) = pages.post(replace, &question).await;

    let took = asked.elapsed();
    assert_eq!(status, StatusCode::OK, "{without}");
    assert!(without.contains("Store this key now"), "{without}");
    assert_eq!(count_of_default(&without), "-", "{without}");
    // Less than the time a page waits for numbers.
    assert!(took < numbers::WAIT, "{took:?}");
    drop(held);
}
