//! The alerts of a torii that runs as a process.

use std::time::Duration;

use torii::store::KeyChange;

use super::common::{ANY_PORT, Served, TestDb, give_key, torii, torii_serve};
use super::{DAY, MINUTE};

/// A home whose torii has something to tell from its start: a key that ends
/// soon.
async fn home(line: &str) -> (tempfile::TempDir, TestDb) {
    let home = tempfile::TempDir::new().unwrap();
    give_key(home.path());
    let words = ["/bin/sh", "-c", line, home.path().to_str().unwrap()];
    let command = serde_json::to_string(&words).unwrap();
    let config = format!("{ANY_PORT}\n[alerts]\ncommand = {command}\n");
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let db = TestDb::new(home.path()).await;
    let store = db.store().await;
    let key = store.create_key("trial", None).await.unwrap().0.id;
    let change = KeyChange {
        expires: Some(Some(std::time::SystemTime::now() + DAY)),
        ..KeyChange::default()
    };
    store.edit_key(key, change).await.unwrap();
    (home, db)
}

async fn until_there(path: &std::path::Path) {
    let there = async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let there = tokio::time::timeout(Duration::from_secs(30), there).await;
    there.unwrap_or_else(|_| panic!("{} did not come", path.display()));
}

#[tokio::test]
async fn a_running_torii_tells_and_a_reload_ends_it() {
    let (home, db) = home("cat > \"$0/new\" && mv \"$0/new\" \"$0/told\"").await;
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    let file = home.path().join("told");
    until_there(&file).await;

    let told = std::fs::read_to_string(file).unwrap();
    assert!(told.contains("\"event\":\"key_expires\""), "{told}");
    std::fs::write(home.path().join("config.toml"), ANY_PORT).unwrap();
    let reload = torii(home.path()).arg("reload").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&reload.stdout),
        "settings: alerts\n"
    );
    let test = torii(home.path()).args(["alerts", "test"]).output();
    assert_eq!(test.unwrap().status.code(), Some(1));
    let log = served.stop();
    assert!(!log.contains("/bin/sh"), "{log}");
}

#[tokio::test]
async fn a_stop_does_not_wait_for_the_command_and_ends_it() {
    let line = "echo $$ > \"$0/new\"; mv \"$0/new\" \"$0/began\"; exec sleep 600";
    let (home, db) = home(line).await;
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    let began = home.path().join("began");
    until_there(&began).await;
    let command: i32 = std::fs::read_to_string(began)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let pid = i32::try_from(served.child.id()).unwrap();
    // SAFETY: a signal to a child that has not been waited for.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let ended = tokio::task::spawn_blocking(move || served.child.wait().unwrap());
    // Of its own it would be ended after ten seconds.
    let ended = tokio::time::timeout(Duration::from_secs(8), ended).await;
    assert!(ended.expect("it waited").unwrap().success());

    let gone = async {
        // SAFETY: signal 0 only asks whether the process is there.
        while unsafe { libc::kill(command, 0) } == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let gone = tokio::time::timeout(MINUTE, gone).await;
    gone.expect("the command still runs");
}
