//! A stop signal ends a gateway that is still starting, whatever it waits for.
//! Those that need a server do nothing unless `TORII_TEST_DATABASE_URL` is set.

mod common;

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use common::{Link, TestDb, give_key, torii_serve};
use sqlx::postgres::{PgPool, PgPoolOptions};

/// The lock torii holds while it brings the schema up to date.
const SCHEMA_LOCK: i64 = 0x74_6f72_6969;

/// A home with a config and a key.
fn home() -> tempfile::TempDir {
    let home = tempfile::TempDir::new().unwrap();
    // So that the start has no warning to give.
    let private = Permissions::from_mode(0o700);
    std::fs::set_permissions(home.path(), private).unwrap();
    std::fs::write(home.path().join("config.toml"), "listen = \"127.0.0.1:0\"").unwrap();
    give_key(home.path());
    home
}

/// `torii serve`, its log in the home. Killed if a test leaves it running.
struct Served(Child);

impl Served {
    fn start(home: &Path, mut command: Command) -> Served {
        let log = std::fs::File::create(home.join("log")).unwrap();
        Served(command.stdout(Stdio::null()).stderr(log).spawn().unwrap())
    }

    /// Sends `signal` and returns how it ended and how long that took.
    async fn stop(&mut self, signal: &str) -> (ExitStatus, Duration) {
        let id = self.0.id().to_string();
        let sent = Command::new("kill").args([signal, &id]).status().unwrap();
        assert!(sent.success());
        let started = Instant::now();
        until(|| self.0.try_wait().unwrap().is_some()).await;
        (self.0.try_wait().unwrap().unwrap(), started.elapsed())
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// Waits until `reached` holds, for longer than any step of a start.
async fn until(mut reached: impl FnMut() -> bool) {
    let started = Instant::now();
    while !reached() {
        assert!(
            started.elapsed() < Duration::from_secs(90),
            "the state was not reached"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Ended on purpose and promptly, leaving no socket and one line in the log.
/// The bound allows for a busy machine and is under every wait of a start.
fn assert_stopped(home: &Path, (status, took): (ExitStatus, Duration)) {
    let log = std::fs::read_to_string(home.join("log")).unwrap();
    assert!(status.success(), "{status:?}\n{log}");
    assert!(took < Duration::from_millis(2500), "{took:?}");
    assert!(!home.join("admin.sock").exists(), "the socket was left");
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("stopped before listening"), "{log}");
}

/// What was given up leaves nothing in the way of the next start.
async fn assert_starts_again(home: &Path, command: Command) {
    let mut served = Served::start(home, command);
    until(|| {
        let log = std::fs::read_to_string(home.join("log")).unwrap();
        log.contains(" listening listen=")
    })
    .await;
    let (status, _) = served.stop("-TERM").await;
    assert!(status.success(), "{status:?}");
}

#[tokio::test]
async fn a_signal_right_after_the_start_is_not_lost() {
    let home = home();
    let mut served = Served::start(home.path(), torii_serve(home.path()));
    // The socket is taken once the handlers are installed.
    until(|| home.path().join("admin.sock").exists()).await;

    let (status, _) = served.stop("-TERM").await;

    assert!(status.success(), "{status:?}");
    assert!(!home.path().join("admin.sock").exists());
}

#[tokio::test]
async fn a_signal_ends_a_start_that_waits_for_the_database_file() {
    for signal in ["-TERM", "-INT"] {
        let home = home();
        let db = TestDb::sqlite(home.path());
        drop(db.store().await);
        let held = db.hold_ledger().await;
        let mut served = Served::start(home.path(), torii_serve(home.path()));
        until(|| home.path().join("admin.sock").exists()).await;

        let ended = served.stop(signal).await;
        held.release().await;

        assert_stopped(home.path(), ended);
        assert_starts_again(home.path(), torii_serve(home.path())).await;
    }
}

/// The address of the test database, naming the sessions `name` and reached
/// through `link` when there is one.
fn address(db: &TestDb, name: &str, link: Option<&Link>) -> String {
    let (_, url) = db.envs().remove(0);
    let mut url = url::Url::parse(&url).unwrap();
    if let Some(link) = link {
        url.set_host(Some(&link.address().ip().to_string()))
            .unwrap();
        url.set_port(Some(link.address().port())).unwrap();
    }
    url.query_pairs_mut().append_pair("application_name", name);
    url.to_string()
}

async fn server(db: &TestDb) -> PgPool {
    let (_, url) = db.envs().remove(0);
    PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap()
}

/// Waits until the session `name` waits for a lock of the kind `locktype`.
async fn until_waiting(pool: &PgPool, name: &str, locktype: &str) {
    let sql = "SELECT COUNT(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid
               WHERE NOT l.granted AND a.application_name = $1 AND l.locktype = $2";
    let waited = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(sql)
                .bind(name)
                .bind(locktype)
                .fetch_one(pool)
                .await
                .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    waited.await.expect("torii does not wait");
}

fn serve_at(home: &Path, address: &str) -> Served {
    let mut command = torii_serve(home);
    command.env("TORII_DATABASE_URL", address);
    Served::start(home, command)
}

fn session_name() -> String {
    format!("torii-{:032x}", rand::random::<u128>())
}

#[tokio::test]
async fn a_signal_ends_a_start_that_waits_for_the_schema_lock() {
    for signal in ["-TERM", "-INT"] {
        let home = home();
        let db = TestDb::new(home.path()).await;
        if !db.is_postgres() {
            return;
        }
        let pool = server(&db).await;
        let mut lock = pool.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(SCHEMA_LOCK)
            .execute(&mut *lock)
            .await
            .unwrap();
        let name = session_name();
        let mut served = serve_at(home.path(), &address(&db, &name, None));
        until_waiting(&pool, &name, "advisory").await;

        let ended = served.stop(signal).await;
        lock.rollback().await.unwrap();

        assert_stopped(home.path(), ended);
        let mut again = torii_serve(home.path());
        again.envs(db.envs());
        assert_starts_again(home.path(), again).await;
    }
}

#[tokio::test]
async fn a_signal_ends_a_start_on_a_path_that_has_stopped_answering() {
    let home = home();
    let db = TestDb::new(home.path()).await;
    let Some((host, port)) = db.server_address() else {
        return;
    };
    let target = tokio::net::lookup_host((host, port)).await.unwrap().next();
    let link = Link::start(target.unwrap()).await;
    let pool = server(&db).await;
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(SCHEMA_LOCK)
        .execute(&mut *lock)
        .await
        .unwrap();
    let name = session_name();
    let mut served = serve_at(home.path(), &address(&db, &name, Some(&link)));
    until_waiting(&pool, &name, "advisory").await;
    link.freeze();
    // The answer to the lock is now lost on the way.
    lock.rollback().await.unwrap();

    let ended = served.stop("-TERM").await;
    link.cut();

    assert_stopped(home.path(), ended);
}

#[tokio::test]
async fn a_signal_ends_a_start_that_waits_to_read_the_accounts() {
    let home = home();
    let db = TestDb::new(home.path()).await;
    if !db.is_postgres() {
        return;
    }
    drop(db.store().await);
    let held = db.hold_accounts().await;
    let pool = server(&db).await;
    let name = session_name();
    let mut served = serve_at(home.path(), &address(&db, &name, None));
    until_waiting(&pool, &name, "relation").await;

    let ended = served.stop("-TERM").await;
    held.release().await;

    assert_stopped(home.path(), ended);
}
