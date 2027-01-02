//! What changes while torii asks, and what the log says of it.

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::extract::FromRef;
use tokio::task::JoinHandle;
use torii::AppState;
use torii::secret::MasterKey;
use tracing::subscriber::NoSubscriber;

use super::common::{ANY_PORT, Served, TestDb, torii_serve};
use super::*;

async fn reload(gateway: &TestGateway, config: &str) {
    std::fs::write(gateway.home.path().join("config.toml"), config).unwrap();
    gateway.gateway.reload().await.unwrap();
}

/// A round as the gateway's own job begins it, by the config in use now.
fn round(gateway: &TestGateway) -> JoinHandle<()> {
    let state = AppState::from_ref(&gateway.gateway);
    tokio::spawn(async move { Asking::default().round(&state).await })
}

#[tokio::test]
async fn what_was_said_by_an_earlier_config_is_not_shown() {
    let (upstream, gateway) = setup(&["one"]).await;
    upstream.enqueue(usage(30));
    round(&gateway).await.unwrap();
    assert_eq!(percent(&gateway, 0).await, [30]);

    let other = FakeUpstream::start().await;
    for config in [
        toml(&other).as_str(),
        &toml(&upstream).replace("go/v1/usage", "other"),
        &toml(&upstream).replace("quota_path", "# quota_path"),
        "",
    ] {
        reload(&gateway, config).await;
        assert!(percent(&gateway, 0).await.is_empty(), "{config}");
    }
    reload(&gateway, &toml(&upstream)).await;
    assert_eq!(percent(&gateway, 0).await, [30]);
}

#[tokio::test]
async fn an_answer_to_an_earlier_config_is_not_shown_either() {
    let (upstream, gateway) = setup(&["one"]).await;
    let release = upstream.enqueue_held(usage(90));
    let round = round(&gateway);
    until_asked(&upstream, 1).await;

    reload(&gateway, &toml(&FakeUpstream::start().await)).await;
    release.send(()).unwrap();
    round.await.unwrap();

    assert!(percent(&gateway, 0).await.is_empty());
}

#[tokio::test]
async fn a_secret_for_a_new_address_does_not_go_to_the_old_one() {
    let (upstream, gateway) = setup(&["one", "two"]).await;
    let other = FakeUpstream::start().await;
    let release = upstream.enqueue_held(usage(30));
    let round = round(&gateway);
    until_asked(&upstream, 1).await;

    reload(&gateway, &toml(&other)).await;
    let app = torii::admin::build_admin_app(gateway.gateway.clone());
    let request = Request::put("/accounts/2/secret")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"secret":"sk-new"}"#))
        .unwrap();
    assert_eq!(app.oneshot(request).await.unwrap().status().as_u16(), 200);
    release.send(()).unwrap();
    round.await.unwrap();

    assert_eq!(upstream.seen().len(), 1, "the second was asked for as well");
    assert!(other.seen().is_empty());
}

#[tokio::test]
async fn an_account_disabled_meanwhile_is_not_asked_for() {
    let (upstream, gateway) = setup(&["one", "two"]).await;
    let release = upstream.enqueue_held(usage(30));
    let round = round(&gateway);
    until_asked(&upstream, 1).await;

    let disabled = gateway.store.set_account_enabled(2, false, None).await;
    assert!(disabled.unwrap());
    release.send(()).unwrap();
    round.await.unwrap();

    assert_eq!(upstream.seen().len(), 1);
}

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_log_says_once_that_it_fails_and_once_that_it_works_again() {
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // A site first reached by another thread could be cached as disabled with
    // a single subscriber.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let (upstream, gateway) = setup(&["one"]).await;
    let mut asking = Asking::default();
    upstream.enqueue(Canned::new(401, &[], vec![b"zz-reply".to_vec()]));
    upstream.enqueue(Canned::new(200, &[], vec![b"zz-reply".to_vec()]));
    upstream.enqueue(usage(30));
    upstream.enqueue(usage(31));

    for _ in 0..4 {
        asking.round(&gateway.state).await;
    }

    let log = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    let about: Vec<_> = log.lines().filter(|line| line.contains("quota")).collect();
    assert_eq!(about.len(), 2, "{log}");
    assert!(
        about[0].contains("WARN") && about[0].contains("401"),
        "{log}"
    );
    assert!(about[1].contains("can be read again"), "{log}");
    assert!(
        !log.contains("zz-reply") && !log.contains("sk-one"),
        "{log}"
    );
}

#[tokio::test]
async fn a_running_torii_asks_from_its_start() {
    let upstream = FakeUpstream::start().await;
    upstream.enqueue(usage(30));
    let home = tempfile::TempDir::new().unwrap();
    let config = format!("{ANY_PORT}\n{}", toml(&upstream));
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let master = MasterKey::load_or_create(&home.path().join("master.key")).unwrap();
    let db = TestDb::new(home.path()).await;
    drop(db.store().await);
    db.add_account("prov", "one", &master.seal(b"sk-one")).await;

    let _served = Served::start(torii_serve(home.path()).envs(db.envs()));

    until_asked(&upstream, 1).await;
    assert_eq!(
        upstream.seen()[0].values("authorization"),
        ["Bearer sk-one"]
    );
}
