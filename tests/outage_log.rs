//! What an outage puts in the log. In a test binary of its own, because the
//! pace of the store's line is kept for the whole process.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use common::{FakeUpstream, TestGateway};
use futures_util::future::join_all;
use tokio::time::Instant;
use tracing::Level;
use tracing::subscriber::NoSubscriber;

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

impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// Captures what this thread logs until the guards are dropped.
fn capture() -> (Captured, impl Sized) {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(Level::INFO)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // thread could be cached as disabled; a second one prevents that.
    let second = tracing::Dispatch::new(NoSubscriber::default());
    let guard = tracing::subscriber::set_default(subscriber);
    (captured, (guard, second))
}

fn count(text: &str, marker: &str) -> usize {
    text.lines().filter(|line| line.contains(marker)).count()
}

const REQUESTS: usize = 16;

/// Needs a server, and does nothing without `TORII_TEST_DATABASE_URL`.
#[tokio::test]
async fn an_outage_logs_each_request_and_the_cause_at_most_once_a_second() {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let Some((gateway, link)) = TestGateway::start_through_link(&toml).await else {
        return;
    };
    let key = gateway.key("caller").await;
    let (captured, _guards) = capture();
    link.cut();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = || {
        client
            .post(gateway.url("/p/prov/v1/messages"))
            .header("x-api-key", &key)
            .send()
    };
    let started = Instant::now();

    let replies = join_all((0..REQUESTS).map(|_| request())).await;

    let seconds = started.elapsed().as_secs();
    for reply in replies {
        assert_eq!(reply.unwrap().status().as_u16(), 503);
    }
    let text = captured.text();
    assert_eq!(count(&text, " ERROR "), 0, "{text}");
    assert_eq!(count(&text, "status=503"), REQUESTS, "{text}");
    let causes = count(&text, "the database cannot be reached: ");
    assert!(causes >= 1, "{text}");
    assert!(causes as u64 <= seconds + 1, "{text}");
}

/// An account that cannot be used is to be disabled, and the database refuses
/// that for each request that meets it.
#[tokio::test]
async fn a_state_that_cannot_be_recorded_is_logged_at_most_once_a_second() {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "not\na header").await;
    let key = gateway.key("caller").await;
    gateway
        .db
        .execute(
            "CREATE TRIGGER refuse BEFORE UPDATE ON accounts
             BEGIN SELECT RAISE(FAIL, 'refused'); END",
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql
             AS $$ BEGIN RAISE SQLSTATE '53100'; END $$;
             CREATE TRIGGER refuse BEFORE UPDATE ON accounts
             FOR EACH ROW EXECUTE FUNCTION refuse()",
        )
        .await;
    let (captured, _guards) = capture();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let started = Instant::now();

    for _ in 0..REQUESTS {
        let request = client.post(gateway.url("/p/prov/v1/messages"));
        let reply = request.header("x-api-key", &key).send().await.unwrap();
        assert_eq!(reply.status().as_u16(), 503);
    }

    let seconds = started.elapsed().as_secs();
    let text = captured.text();
    let lines = count(&text, "cannot record the account's state");
    assert!(lines >= 1, "{text}");
    assert!(lines as u64 <= seconds + 1, "{text}");
}

/// Needs a server, and does nothing without `TORII_TEST_DATABASE_URL`.
#[tokio::test]
async fn a_full_disk_is_logged_as_an_error_with_its_code() {
    let gateway = TestGateway::start("").await;
    if !gateway.db.is_postgres() {
        return;
    }
    let refuse = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql
                  AS $$ BEGIN RAISE SQLSTATE '53100'; END $$;
                  CREATE TRIGGER refuse BEFORE INSERT ON gateway_keys
                  FOR EACH ROW EXECUTE FUNCTION refuse()";
    gateway.db.execute("", refuse).await;
    let (captured, _guards) = capture();

    let operator =
        torii::admin::client::Client::connect_to(&gateway.home.path().join("admin.sock")).unwrap();
    let new = torii::admin::NewKey {
        project: None,
        label: "refused".to_string(),
        providers: None,
        limits: Vec::new(),
        expires: None,
    };
    for _ in 0..2 {
        let result: Result<torii::admin::CreatedKey, _> =
            operator.send(hyper::Method::POST, "/keys", &new).await;
        assert!(result.is_err());
    }

    let text = captured.text();
    assert_eq!(count(&text, " ERROR "), 1, "{text}");
    assert_eq!(count(&text, "the store cannot be used"), 1, "{text}");
    assert_eq!(count(&text, "(SQLSTATE 53100)"), 1, "{text}");
}
