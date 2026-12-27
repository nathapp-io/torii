//! The socket file: who may use it, and what happens when it is absent or old.

use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use torii::paths::Home;
use torii::{Setup, serve};

use super::common::{TestDb, give_key, setup};
use super::support::*;

const COMMANDS: [&[&str]; 12] = [
    &["key", "create", "a"],
    &["key", "list"],
    &["key", "enable", "1"],
    &["key", "disable", "1"],
    &["key", "limit", "1"],
    &["account", "add", "prov", "one"],
    &["account", "list"],
    &["account", "enable", "1"],
    &["account", "disable", "1"],
    &["account", "order", "prov", "one"],
    &["status"],
    &["usage"],
];

#[tokio::test]
async fn cli_without_running_gateway_exits_1_with_message() {
    let tmp = tempfile::TempDir::new().unwrap();
    let socket = tmp.path().join("admin.sock");
    let message = format!("gateway is not running (no socket at {})", socket.display());

    for args in COMMANDS {
        let ran = run_in(tmp.path(), args, b"sk-marker\n").await;

        assert_eq!(ran.code, Some(1), "{args:?}");
        assert!(ran.stderr.contains(&message), "{args:?}: {}", ran.stderr);
    }
    // The CLI never creates the database or the master key.
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_socket_nothing_answers_on_is_reported_differently() {
    let tmp = tempfile::TempDir::new().unwrap();
    stale_socket(&tmp.path().join("admin.sock"));

    let ran = run_in(tmp.path(), &["status"], b"").await;

    assert_eq!(ran.code, Some(1));
    assert!(ran.stderr.contains("not answering"), "{}", ran.stderr);
}

#[tokio::test]
async fn a_relative_home_is_refused_before_any_socket_is_connected_to() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(tmp.path().join("rel")).unwrap();
    let listener = UnixListener::bind(tmp.path().join("rel/admin.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let dir = tmp.path().to_path_buf();

    for args in COMMANDS {
        let dir = dir.clone();
        let output = tokio::task::spawn_blocking(move || {
            assert_cmd::Command::new(env!("CARGO_BIN_EXE_torii"))
                .args(args)
                .current_dir(dir)
                .env("TORII_HOME", "rel")
                .write_stdin("sk-marker\n")
                .timeout(Duration::from_secs(10))
                .output()
                .unwrap()
        })
        .await
        .unwrap();

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(
            stderr.contains("not an absolute path"),
            "{args:?}: {stderr}"
        );
    }
    let accepted = listener.accept().map(drop);
    assert_eq!(accepted.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

/// A home with a config for a gateway on a free loopback port.
fn home() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::TempDir::new().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let config = format!("listen = \"{}\"", port.local_addr().unwrap());
    std::fs::write(tmp.path().join("config.toml"), config).unwrap();
    let dir = tmp.path().to_path_buf();
    (tmp, dir)
}

/// A socket file nobody listens on. A child that a parallel test is starting
/// may hold the dropped listener for a moment, so this waits until it is gone.
fn stale_socket(path: &Path) {
    drop(UnixListener::bind(path).unwrap());
    for _ in 0..500 {
        match UnixStream::connect(path) {
            Err(error) if error.kind() == ErrorKind::ConnectionRefused => return,
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("something still listens on {}", path.display());
}

async fn answering(dir: &Path) -> bool {
    for _ in 0..500 {
        if run_in(dir, &["status"], b"").await.code == Some(0) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn admin_socket_is_0600() {
    let (_tmp, dir) = home();
    let socket = dir.join("admin.sock");
    let db = TestDb::new(&dir).await;
    give_key(&dir);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(setup(&dir, &db), async move {
        stopped.await.ok();
    }));
    assert!(answering(&dir).await);

    let metadata = std::fs::metadata(&socket).unwrap();
    assert!(metadata.file_type().is_socket());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    assert!(!socket.exists());
}

#[tokio::test]
async fn a_stale_socket_is_replaced_and_a_live_one_is_not_taken() {
    let (_tmp, dir) = home();
    stale_socket(&dir.join("admin.sock"));
    let db = TestDb::new(&dir).await;
    give_key(&dir);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(setup(&dir, &db), async move {
        stopped.await.ok();
    }));
    assert!(answering(&dir).await);

    let second = serve(setup(&dir, &db), async {}).await;

    let error = format!("{:#}", second.unwrap_err());
    assert!(error.contains("already"), "{error}");
    assert!(answering(&dir).await);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_listener_that_holds_no_lock_is_not_taken_either() {
    let (_tmp, dir) = home();
    let _live = UnixListener::bind(dir.join("admin.sock")).unwrap();

    let error = serve(Setup::at(Home { dir: dir.clone() }), async {})
        .await
        .unwrap_err();

    assert!(format!("{error:#}").contains("already"), "{error:#}");
    assert!(dir.join("admin.sock").exists());
}

#[tokio::test]
async fn a_file_that_is_not_a_socket_is_left_alone() {
    let (_tmp, dir) = home();
    std::fs::write(dir.join("admin.sock"), "keep").unwrap();

    let error = serve(Setup::at(Home { dir: dir.clone() }), async {})
        .await
        .unwrap_err();

    assert!(format!("{error:#}").contains("not a socket"), "{error:#}");
    assert_eq!(
        std::fs::read_to_string(dir.join("admin.sock")).unwrap(),
        "keep"
    );
}
