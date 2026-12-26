//! `serve` and the `torii serve` command against a temporary home directory.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use torii::paths::Home;
use torii::serve;

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn free_address() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().to_string()
}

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
async fn serve_answers_until_told_to_stop_and_keeps_files_private() {
    let tmp = tempfile::TempDir::new().unwrap();
    let address = free_address();
    let dir = tmp.path().join("home");
    let home = Home { dir: dir.clone() };
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(home.config(), format!("listen = \"{address}\"")).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();

    let server = tokio::spawn(serve(home, async move {
        stopped.await.ok();
    }));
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

    let error = serve(Home { dir: dir.clone() }, async {})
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
    serve(Home { dir: dir.clone() }, async {})
        .await
        .unwrap_err();

    assert_eq!(mode(&dir), 0o700);
}

/// The data listener must hand each caller's address to the handler.
#[tokio::test]
async fn a_served_gateway_refuses_a_bad_key() {
    let tmp = tempfile::TempDir::new().unwrap();
    let address = free_address();
    let home = Home {
        dir: tmp.path().to_path_buf(),
    };
    std::fs::write(home.config(), format!("listen = \"{address}\"")).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(home, async move {
        stopped.await.ok();
    }));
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

    let error = serve(home, async {}).await.unwrap_err();

    assert!(format!("{error:#}").contains("absolute"), "{error:#}");
    assert!(!Path::new(".torii").exists());
}

#[tokio::test]
async fn the_command_serves_and_stops_cleanly_on_each_signal() {
    for signal in ["-TERM", "-INT"] {
        let tmp = tempfile::TempDir::new().unwrap();
        let address = free_address();
        let config = tmp.path().join("config.toml");
        std::fs::write(config, format!("listen = \"{address}\"")).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_torii"))
            .arg("serve")
            .env("TORII_HOME", tmp.path())
            .spawn()
            .unwrap();
        let up = healthy(&address).await;

        let kill = Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap();
        let status = child.wait().unwrap();

        assert!(up && kill.success(), "{signal}");
        assert!(status.success(), "{signal}: {status}");
    }
}

#[tokio::test]
async fn the_log_has_no_colour_codes_when_stderr_is_not_a_terminal() {
    let tmp = tempfile::TempDir::new().unwrap();
    let address = free_address();
    let config = tmp.path().join("config.toml");
    std::fs::write(config, format!("listen = \"{address}\"")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_torii"))
        .arg("serve")
        .env("TORII_HOME", tmp.path())
        .env_remove("NO_COLOR")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let up = healthy(&address).await;

    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();

    let log = String::from_utf8_lossy(&output.stderr);
    assert!(up && log.contains("listening"), "{log}");
    assert!(!log.contains('\u{1b}'), "{log:?}");
}

#[test]
fn the_command_explains_its_usage() {
    let output = Command::new(env!("CARGO_BIN_EXE_torii")).output().unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("torii serve"));
}
