//! A change is finished, and leaves its log line, also for a caller who leaves
//! while the database holds it up.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use tracing::subscriber::NoSubscriber;

use crate::AppState;
use crate::admin::{KeyEdit, NewAccount, NewKey, NewProject, ProjectEdit};
use crate::admin::{accounts, keys, projects};
use crate::clock::SystemClock;
use crate::config::Config;
use crate::pool::Pool;
use crate::secret::MasterKey;
use crate::testdb::{Held, TestDb};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What this thread logs until the guards are dropped.
fn capture() -> (Captured, impl Sized) {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // test's thread could be cached as disabled; a second one prevents that.
    let second = tracing::Dispatch::new(NoSubscriber::default());
    let guard = tracing::subscriber::set_default(subscriber);
    (captured, (guard, second))
}

struct Gateway {
    state: AppState,
    db: TestDb,
    log: Captured,
}

impl Gateway {
    async fn start(log: Captured) -> Gateway {
        let db = TestDb::temporary().await;
        let store = db.store().await;
        let master = MasterKey::generate();
        let check = master.seal(b"torii master key check");
        store.keep_master_check(&check).await.unwrap();
        let clock = Arc::new(SystemClock);
        let toml = "[providers.prov]\nbase_url = \"https://example.test\"";
        let state = AppState {
            config: Arc::new(Config::parse(toml).unwrap()),
            arrival: Default::default(),
            master: Arc::new(crate::sealer::Sealer::new(master, false)),
            master_check: Some(check.into()),
            pool: Arc::new(Pool::new(store.clone(), clock.clone())),
            store,
            clock,
            http: crate::http_client().unwrap(),
            slowdown: Arc::default(),
            retries: Default::default(),
            load: Arc::default(),
            refusals: Arc::default(),
            attempts: Arc::default(),
            requests: Arc::default(),
            alerts: Arc::default(),
            chatgpt: Arc::default(),
        };
        Gateway { state, db, log }
    }

    /// Keeps every change from being written.
    async fn hold(&self) -> Held {
        if !self.db.is_postgres() {
            return self.db.hold_ledger().await;
        }
        let mut held = self.db.hold_writes("gateway_keys").await;
        held.execute("LOCK TABLE projects, accounts IN EXCLUSIVE MODE")
            .await;
        held
    }

    /// Starts `change`, leaves it at its first wait, and then waits for the
    /// line that says it was made.
    async fn left(&self, change: impl Future, said: &str) {
        self.left_by(change, said, "cli").await
    }

    async fn left_by(&self, change: impl Future, said: &str, by: &str) {
        let held = self.hold().await;
        let ended = change.now_or_never().is_some();
        held.release().await;
        assert!(!ended, "{said}: it ended before the caller left");
        let line = format!(": {said} by=\"{by}\"");
        let logged = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let log = String::from_utf8(self.log.0.lock().unwrap().clone()).unwrap();
                if log.lines().any(|found| found.ends_with(&line)) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        logged
            .await
            .unwrap_or_else(|_| panic!("not logged: {said}"));
    }
}

fn label(label: &str) -> NewKey {
    NewKey {
        label: label.to_string(),
        providers: None,
        limits: Vec::new(),
        project: None,
        expires: None,
    }
}

#[tokio::test]
async fn a_replaced_key_is_logged_though_its_caller_leaves() {
    let (log, _guards) = capture();
    let gateway = Gateway::start(log).await;
    let state = &gateway.state;
    let (_, old) = state.store.create_key("a", None).await.unwrap();

    let replace = keys::replace_key(state, 1, "cli");
    gateway.left(replace, "key replaced key_id=1").await;

    assert!(state.store.find_key(&old).await.unwrap().is_none());
}

#[tokio::test]
async fn every_change_is_finished_and_logged_for_a_caller_that_leaves() {
    let (log, _guards) = capture();
    let gateway = Gateway::start(log).await;
    let state = &gateway.state;
    let rules = ["day:requests=1".to_string()];
    let project = NewProject {
        name: "p".to_string(),
        providers: None,
        limits: Vec::new(),
    };
    let edit = ProjectEdit {
        name: Some("q".to_string()),
        providers: None,
        all_providers: false,
    };
    let account = NewAccount {
        provider: "prov".to_string(),
        name: "one".to_string(),
        secret: "sk-marker".to_string().into(),
    };
    let relabel = KeyEdit {
        label: Some("b".to_string()),
        project: None,
        providers: None,
        all_providers: false,
        expires: None,
        no_expiry: false,
    };

    let change = projects::create_project(state, project, "cli");
    gateway.left(change, "project created project_id=2").await;
    let change = projects::edit_project(state, "p", edit, "cli");
    gateway.left(change, "project changed project_id=2").await;
    let change = projects::set_project_limits(state, "q", &rules, "cli");
    gateway
        .left(change, "project limits set project_id=2")
        .await;
    let change = projects::set_project_enabled(state, "q", false, None, "cli");
    gateway.left(change, "project disabled project_id=2").await;
    let change = projects::set_project_enabled(state, "q", true, None, "cli");
    gateway.left(change, "project enabled project_id=2").await;
    let change = projects::delete_project(state, "q", None, "cli");
    gateway.left(change, "project deleted project_id=2").await;

    let change = keys::create_key(state, label("a"), None, "cli");
    gateway.left(change, "key created key_id=1").await;
    let change = keys::edit_key(state, 1, relabel, "cli");
    gateway.left(change, "key changed key_id=1").await;
    let change = keys::set_key_enabled(state, 1, false, "cli");
    gateway.left(change, "key disabled key_id=1").await;
    let change = keys::set_key_enabled(state, 1, true, "cli");
    gateway.left(change, "key enabled key_id=1").await;
    let change = keys::set_key_limits(state, 1, &rules, "cli");
    gateway.left(change, "key limits set key_id=1").await;
    let change = keys::delete_key(state, 1, "cli");
    gateway.left(change, "key deleted key_id=1").await;

    let change = accounts::add_account(state, account, "cli");
    gateway.left(change, "account added account_id=1").await;
    let change = accounts::disable_account(state, 1, "cli");
    gateway.left(change, "account disabled account_id=1").await;
    let change = accounts::enable_account(state, 1, "cli");
    gateway.left(change, "account enabled account_id=1").await;
    let secret = "sk-marker-new".to_string();
    let change = accounts::replace_secret(state, 1, secret.into(), "cli");
    gateway
        .left(change, "account secret replaced account_id=1")
        .await;
    let order = ["one".to_string()];
    let change = accounts::order_accounts(state, "prov", &order, "cli");
    gateway
        .left(change, "account order set provider=\"prov\"")
        .await;
    let change = accounts::delete_account(state, 1, "cli");
    gateway.left(change, "account deleted account_id=1").await;
    assert!(state.store.list_accounts(None).await.unwrap().is_empty());
}

fn move_key() -> KeyEdit {
    KeyEdit {
        label: Some("moved".into()),
        project: Some("destination".into()),
        providers: None,
        all_providers: false,
        expires: None,
        no_expiry: false,
    }
}

#[tokio::test]
async fn a_reused_name_after_lookup_does_not_redirect_a_project_action() {
    let gateway = Gateway::start(Captured::default()).await;
    let state = &gateway.state;
    let store = &state.store;
    store.create_key("original", None).await.unwrap();
    store
        .create_project("destination", None, &[])
        .await
        .unwrap();
    let shown = projects::projects(state).await.ok().unwrap().pop().unwrap();
    let key = keys::keys(state).await.ok().unwrap().pop().unwrap();
    store
        .edit_project("destination", Some("renamed"), None)
        .await
        .unwrap();
    store
        .create_project("destination", None, &[])
        .await
        .unwrap();

    for enabled in [false, true] {
        store
            .set_project_enabled("destination", !enabled)
            .await
            .unwrap();
        assert!(
            projects::set_project_enabled(state, &shown.name, enabled, Some(shown.id), "ui")
                .await
                .is_err()
        );
        assert_eq!(
            store
                .project_listing()
                .await
                .unwrap()
                .iter()
                .find(|p| p.name == "destination")
                .unwrap()
                .enabled,
            !enabled
        );
    }
    assert!(
        projects::delete_project(state, &shown.name, Some(shown.id), "ui")
            .await
            .is_err()
    );
    let mut new = label("new");
    new.project = Some(shown.name.clone());
    assert!(
        keys::create_key(state, new, Some(shown.id), "ui")
            .await
            .is_err()
    );
    assert!(
        keys::save_key(state, &key, Some(move_key()), shown.id, None)
            .await
            .is_err()
    );
    let listed = store.list_keys().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].project, "default");
}

#[tokio::test]
async fn a_key_form_finishes_with_its_limits_when_the_caller_leaves() {
    let (log, _guards) = capture();
    let gateway = Gateway::start(log).await;
    let state = &gateway.state;
    let store = &state.store;
    store.create_key("original", None).await.unwrap();
    let project = store
        .create_project("destination", None, &[])
        .await
        .unwrap();
    let shown = keys::keys(state).await.ok().unwrap().pop().unwrap();
    let change = keys::save_key(
        state,
        &shown,
        Some(move_key()),
        project.id,
        Some(vec!["day:requests=5".into()]),
    );
    gateway
        .left_by(change, "key limits set key_id=1", "ui")
        .await;
    let key = keys::keys(state).await.ok().unwrap().pop().unwrap();
    assert_eq!(key.label, "moved");
    assert_eq!(key.project, "destination");
    assert_eq!(key.limits, ["day:requests=5"]);
}

#[tokio::test]
async fn concurrent_key_forms_cannot_overwrite_a_new_limit() {
    let gateway = Gateway::start(Captured::default()).await;
    let state = &gateway.state;
    state.store.create_key("original", None).await.unwrap();
    let shown = keys::keys(state).await.ok().unwrap().pop().unwrap();
    let save = |limit: &str| keys::save_key(state, &shown, None, 1, Some(vec![limit.into()]));
    let (first, second) = tokio::join!(save("day:requests=5"), save("day:requests=7"));
    let (conflict, winner) = match (first, second) {
        (Ok(_), Err(e)) => (e, "day:requests=5"),
        (Err(e), Ok(_)) => (e, "day:requests=7"),
        _ => panic!("expected one successful write"),
    };
    assert_eq!(conflict.status, 409);
    let key = keys::keys(state).await.ok().unwrap().pop().unwrap();
    assert_eq!(key.limits, [winner]);
}
