//! `torii serve` with `TORII_LOG_FILE`.

mod common;

use std::fs;
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use common::{ANY_PORT, TestDb, give_key, torii_serve};
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(60);

/// A process that is killed when a test ends.
struct Serving(Child);

impl Serving {
    /// The code it exits with by itself.
    fn code(&mut self) -> Option<i32> {
        let end = Instant::now() + LIMIT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status.code();
            }
            assert!(Instant::now() < end, "it serves");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Ends it and returns what it wrote to stderr.
    fn stop(mut self) -> String {
        use std::io::Read;
        self.0.kill().unwrap();
        self.0.wait().unwrap();
        let mut said = String::new();
        let mut stderr = self.0.stderr.take().unwrap();
        stderr.read_to_string(&mut said).unwrap();
        said
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

async fn home() -> (TempDir, TestDb) {
    let home = TempDir::new().unwrap();
    let config = format!("{ANY_PORT}\n[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n");
    fs::write(home.path().join("config.toml"), config).unwrap();
    give_key(home.path());
    let db = TestDb::new(home.path()).await;
    (home, db)
}

fn serve(home: &Path, db: &TestDb, log: &str) -> Serving {
    let mut command = torii_serve(home);
    command.envs(db.envs()).env("TORII_LOG_FILE", log);
    Serving(command.stderr(Stdio::piped()).spawn().unwrap())
}

/// The address in the log at `path`, once torii listens.
fn address(path: &Path) -> String {
    let end = Instant::now() + LIMIT;
    loop {
        let log = fs::read_to_string(path).unwrap_or_default();
        if let Some((_, rest)) = log.rsplit_once(" listening listen=") {
            return rest.split(' ').next().unwrap().to_string();
        }
        assert!(Instant::now() < end, "it does not listen: {log}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A request that is refused, which is one line in the log.
async fn refused(address: &str) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let reply = client.post(format!("http://{address}/p/prov/x")).send();
    assert_eq!(reply.await.unwrap().status().as_u16(), 401);
}

#[tokio::test]
async fn the_log_goes_to_the_file_and_not_to_stderr() {
    let (home, db) = home().await;
    let path = home.path().join("torii.log");
    // One line away from being full.
    fs::write(&path, vec![b'x'; 10 * 1024 * 1024 - 10]).unwrap();
    let serving = serve(home.path(), &db, path.to_str().unwrap());

    refused(&address(&path)).await;

    let said = serving.stop();
    assert_eq!(said, "", "all is in the file");
    let log = fs::read_to_string(&path).unwrap();
    assert!(log.contains("status=401"), "{log}");
    assert!(!log.contains('\u{1b}'), "{log}");
    let old = fs::metadata(home.path().join("torii.log.1")).unwrap();
    assert_eq!(old.len(), 10 * 1024 * 1024 - 10);
}

#[tokio::test]
async fn torii_serves_on_when_the_file_cannot_be_written() {
    let (home, db) = home().await;
    let logs = home.path().join("logs");
    fs::create_dir(&logs).unwrap();
    let path = logs.join("torii.log");
    let serving = serve(home.path(), &db, path.to_str().unwrap());
    let address = address(&path);

    fs::remove_dir_all(&logs).unwrap();
    refused(&address).await;
    refused(&address).await;

    let said = serving.stop();
    assert_eq!(
        said.matches("cannot write the log file").count(),
        1,
        "{said}"
    );
    assert_eq!(said.matches("status=401").count(), 2, "{said}");
}

#[tokio::test]
async fn a_relative_path_is_refused_and_an_empty_one_is_none() {
    let (home, db) = home().await;
    let mut refused = serve(home.path(), &db, "torii.log");

    assert_eq!(refused.code(), Some(1));
    let said = refused.stop();
    assert!(
        said.contains("TORII_LOG_FILE must be an absolute path"),
        "{said}"
    );
    let mut command = torii_serve(home.path());
    command.envs(db.envs()).env("TORII_LOG_FILE", "");
    // It waits for the line on stderr that says where torii listens.
    common::Served::start(&mut command);
}
