//! `serve` and the `torii serve` command against a temporary home directory.

mod common;
#[path = "serve/core.rs"]
mod core;

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{ANY_PORT, Served, TestDb, give_key, serve_listening, setup, torii, torii_serve};
use torii::paths::Home;
use torii::{Setup, serve};

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Refuses connections. No test can take it: a listener that asks for any free
/// port is never given one this low.
const REFUSING: &str = "127.0.0.1:1";

async fn healthy(address: &str) -> bool {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for _ in 0..500 {
        let url = format!("http://{address}/healthz");
        if client
            .get(&url)
            .send()
            .await
            .is_ok_and(|r| r.status() == 200)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn serve_on_sqlite_answers_until_told_to_stop_and_keeps_its_files_private() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("home");
    let home = Home { dir: dir.clone() };
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(home.config(), ANY_PORT).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();

    let (server, address) = serve_listening(Setup::at(home), async move {
        stopped.await.ok();
    })
    .await;
    assert!(healthy(&address).await);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();

    assert_eq!(mode(&dir.join("gateway.db")), 0o600);
    assert_eq!(mode(&dir.join("master.key")), 0o600);
}

#[tokio::test]
async fn serve_creates_a_missing_home_for_its_owner_only() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("a/b");

    let error = serve(Setup::at(Home { dir: dir.clone() }), async {})
        .await
        .unwrap_err();

    assert!(format!("{error:#}").contains("config"), "{error:#}");
    assert_eq!(mode(&dir), 0o700);
}

#[tokio::test]
async fn serve_closes_an_existing_home_to_group_and_others() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("home");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    // It stops at the missing config, after the directory is dealt with.
    serve(Setup::at(Home { dir: dir.clone() }), async {})
        .await
        .unwrap_err();

    assert_eq!(mode(&dir), 0o700);
}

/// The data listener must hand each caller's address to the handler.
#[tokio::test]
async fn a_served_gateway_refuses_a_bad_key() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("config.toml"), ANY_PORT).unwrap();
    let db = TestDb::new(tmp.path()).await;
    give_key(tmp.path());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (server, address) = serve_listening(setup(tmp.path(), &db), async move {
        stopped.await.ok();
    })
    .await;
    assert!(healthy(&address).await);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let reply = client
        .get(format!("http://{address}/p/prov/v1/models"))
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status(), 401);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn serve_refuses_a_relative_home() {
    let home = Home {
        dir: PathBuf::from(".torii"),
    };

    let error = serve(Setup::at(home), async {}).await.unwrap_err();

    assert!(format!("{error:#}").contains("absolute"), "{error:#}");
    assert!(!Path::new(".torii").exists());
}

#[tokio::test]
async fn the_command_serves_and_stops_cleanly_on_each_signal() {
    for signal in ["-TERM", "-INT"] {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("config.toml"), ANY_PORT).unwrap();
        let db = TestDb::new(tmp.path()).await;
        give_key(tmp.path());
        let mut served = Served::start(torii_serve(tmp.path()).envs(db.envs()));
        let up = healthy(&served.address).await;

        let kill = Command::new("kill")
            .args([signal, &served.child.id().to_string()])
            .status()
            .unwrap();
        let status = served.child.wait().unwrap();

        assert!(up && kill.success(), "{signal}");
        assert!(status.success(), "{signal}: {status}");
    }
}

#[tokio::test]
async fn the_log_has_no_colour_codes_when_stderr_is_not_a_terminal() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("config.toml"), ANY_PORT).unwrap();
    let db = TestDb::new(tmp.path()).await;
    give_key(tmp.path());
    let mut command = torii_serve(tmp.path());
    command.envs(db.envs()).env_remove("NO_COLOR");
    let mut served = Served::start(&mut command);
    let up = healthy(&served.address).await;

    let log = served.stop();
    assert!(up && log.contains("listening"), "{log}");
    assert!(!log.contains('\u{1b}'), "{log:?}");
    let version = format!("version=\"{}\"", torii::VERSION);
    assert!(log.contains(&version), "{log}");
    let database = match db.is_postgres() {
        true => "database=\"postgresql\"",
        false => "database=\"sqlite\"",
    };
    assert!(log.contains(database), "{log}");
    assert_eq!(tmp.path().join("gateway.db").exists(), !db.is_postgres());
}

#[test]
fn the_command_explains_its_usage() {
    let output = Command::new(env!("CARGO_BIN_EXE_torii")).output().unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("torii serve"));
}

#[test]
fn the_other_commands_do_not_read_the_database_variables() {
    let tmp = tempfile::TempDir::new().unwrap();

    for command in [
        &["key", "list"][..],
        &["account", "list"],
        &["status"],
        &["usage"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_torii"))
            .args(command)
            .env("TORII_HOME", tmp.path())
            .env("TORII_DATABASE_URL", "not an address")
            .env("TORII_DATABASE_URL_FILE", "/absent")
            .output()
            .unwrap();

        let text = String::from_utf8_lossy(&output.stderr);
        assert!(
            text.contains("gateway is not running"),
            "{command:?}: {text}"
        );
    }
}

/// Runs `torii serve` with these variables, which must make it give up within
/// ten seconds, and returns what it wrote.
fn refused(variables: &[(&str, &str)]) -> String {
    let tmp = tempfile::TempDir::new().unwrap();
    let config = tmp.path().join("config.toml");
    std::fs::write(config, ANY_PORT).unwrap();
    let mut child = torii_serve(tmp.path())
        .envs(variables.iter().copied())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let ended = child.try_wait().unwrap();
    child.kill().ok();
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        ended.is_some_and(|status| !status.success()),
        "{ended:?}: {text}"
    );
    assert!(!tmp.path().join("gateway.db").exists(), "{text}");
    text
}

#[test]
fn the_command_gives_up_on_a_database_it_cannot_reach() {
    let url = format!("postgres://torii:secret@{REFUSING}/torii");

    let text = refused(&[("TORII_DATABASE_URL", &url)]);

    assert!(
        text.contains(
            "cannot open the database: the database cannot be reached: connection refused"
        ),
        "{text}"
    );
}

#[tokio::test]
async fn the_command_refuses_to_start_on_a_server_that_takes_no_writes() {
    let db = TestDb::temporary().await;
    let Some(role) = db.role().await else {
        return;
    };
    role.set_read_only(true).await;
    let url = role.url().to_string();

    let start = move || refused(&[("TORII_DATABASE_URL", &url)]);
    let text = tokio::task::spawn_blocking(start).await.unwrap();

    assert!(
        text.contains(
            "cannot open the database: the database cannot be reached: \
             the server does not accept writes"
        ),
        "{text}"
    );
}

#[test]
fn the_command_refuses_a_variable_that_would_move_the_connection() {
    let url = "postgres://torii:secret@localhost/torii";

    let text = refused(&[("TORII_DATABASE_URL", url), ("PGHOSTADDR", "192.0.2.1")]);

    assert!(text.contains("PGHOSTADDR"), "{text}");
}

/// A port the system had free a moment ago, for a config file that must name
/// one.
fn free_port() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

/// A command that must end by itself within ten seconds: its code and stderr.
fn ended(command: &mut Command) -> (Option<i32>, String) {
    let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = child.try_wait().unwrap();
    child.kill().ok();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(status.is_some(), "it did not end: {stderr}");
    (status.and_then(|status| status.code()), stderr)
}

#[tokio::test]
async fn the_config_file_may_be_named_outside_the_home() {
    let home = tempfile::TempDir::new().unwrap();
    let elsewhere = tempfile::TempDir::new().unwrap();
    let file = elsewhere.path().join("torii.toml");
    let address = free_port();
    std::fs::write(&file, format!("listen = \"{address}\"\n")).unwrap();
    let db = TestDb::new(home.path()).await;
    give_key(home.path());

    let mut command = torii_serve(home.path());
    command.env("TORII_CONFIG_FILE", &file).envs(db.envs());
    let served = Served::start(&mut command);

    assert_eq!(served.address, address.to_string());
    assert!(healthy(&served.address).await);
    assert!(!home.path().join("config.toml").exists());
}

#[tokio::test]
async fn a_reload_takes_over_a_provider_of_the_named_config_file() {
    let home = tempfile::TempDir::new().unwrap();
    let elsewhere = tempfile::TempDir::new().unwrap();
    let file = elsewhere.path().join("torii.toml");
    std::fs::write(&file, ANY_PORT).unwrap();
    let db = TestDb::new(home.path()).await;
    give_key(home.path());
    let mut command = torii_serve(home.path());
    command.env("TORII_CONFIG_FILE", &file).envs(db.envs());
    let _served = Served::start(&mut command);
    let late = "[providers.late]\nbase_url = \"https://late.test\"\n";
    std::fs::write(&file, format!("{ANY_PORT}\n{late}")).unwrap();

    // The CLI reads nothing itself: the running gateway takes the file.
    let ran = torii(home.path()).arg("reload").output().unwrap();

    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "added: late\n");
    assert!(!home.path().join("config.toml").exists());
}

#[test]
fn the_command_names_a_config_file_it_cannot_read() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let missing = tmp.path().join("elsewhere.toml");

    let named = {
        let mut command = torii_serve(&home);
        command.env("TORII_CONFIG_FILE", &missing);
        ended(&mut command)
    };
    let unnamed = {
        let mut command = torii_serve(&home);
        ended(&mut command)
    };

    let path = missing.display().to_string();
    assert_eq!(named.0, Some(1), "{}", named.1);
    assert!(named.1.contains(&path), "{}", named.1);
    // Without the variable the file in the home is the one it looks for.
    let in_home = home.join("config.toml").display().to_string();
    assert!(!named.1.contains(&in_home), "{}", named.1);
    assert_eq!(unnamed.0, Some(1), "{}", unnamed.1);
    assert!(unnamed.1.contains(&in_home), "{}", unnamed.1);
}

#[tokio::test]
async fn a_refused_sign_in_and_a_missing_database_are_named_at_start() {
    let db = TestDb::temporary().await;
    let Some((_, url)) = db.envs().pop() else {
        return;
    };
    let mut wrong = url::Url::parse(&url).unwrap();
    wrong.set_password(Some("not-the-password")).unwrap();
    let mut absent = url::Url::parse(&url).unwrap();
    absent.set_path("no_such_database");

    let signed = refused(&[("TORII_DATABASE_URL", wrong.as_str())]);
    let found = refused(&[("TORII_DATABASE_URL", absent.as_str())]);

    assert!(signed.contains("sign-in refused"), "{signed}");
    assert!(
        found.contains("there is no such database or schema"),
        "{found}"
    );
}
