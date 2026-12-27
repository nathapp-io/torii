//! Which key and database a reset says it used, and a key named by
//! `TORII_MASTER_KEY_FILE`.

use std::path::PathBuf;

use torii::secret::MasterKey;

use super::support::*;

const SAME_VARIABLES: &str = "set the same ones here";

fn database_line(lost: &Fresh) -> String {
    match lost.db.is_postgres() {
        true => "database: PostgreSQL".to_string(),
        false => format!(
            "database: SQLite at {}",
            lost.path().join("gateway.db").display()
        ),
    }
}

/// The server's address, which is never printed.
fn assert_no_address(lost: &Fresh, ran: &Ran) {
    if let Some((host, port)) = lost.db.server_address() {
        for text in [&ran.stdout, &ran.stderr] {
            assert!(!text.contains(&format!("{host}:{port}")), "{text}");
            assert!(!text.contains("postgres://"), "{text}");
        }
    }
}

#[tokio::test]
async fn a_dry_run_and_a_reset_say_which_key_and_database() {
    let lost = Lost::new().await;
    let key = lost.key_path().display().to_string();
    let line = format!("master key: {key} (from the home directory)");

    let dry = lost.reset(&[]);
    let ran = lost.reset(&["--discard-secrets"]);

    for run in [&dry, &ran] {
        assert!(run.stderr.contains(&line), "{}", run.stderr);
        assert!(run.stderr.contains(&database_line(&lost)), "{}", run.stderr);
        assert_no_address(&lost, run);
    }
    assert!(dry.stderr.contains(SAME_VARIABLES), "{}", dry.stderr);
    assert!(
        dry.stderr.contains("TORII_MASTER_KEY_FILE"),
        "{}",
        dry.stderr
    );
}

/// A key of its own in a file outside the home's usual name.
fn named_key(lost: &Fresh) -> (PathBuf, MasterKey) {
    let path = lost.path().join("named.key");
    MasterKey::load_or_create(&path).unwrap();
    let key = MasterKey::load(&path).unwrap();
    (path, key)
}

#[tokio::test]
async fn a_named_key_file_is_the_one_used() {
    let lost = Lost::new().await;
    let (path, key) = named_key(&lost);
    let envs = [("TORII_MASTER_KEY_FILE", path.as_path())];
    let line = format!(
        "master key: {} (from TORII_MASTER_KEY_FILE)",
        path.display()
    );

    let args = ["master-key", "reset", "--discard-secrets"];
    let ran = run_with(lost.path(), &lost.db, &args, b"", &envs);

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.contains(&line), "{}", ran.stderr);
    assert!(lost.check_opens_with(&key).await);
}

#[tokio::test]
async fn a_named_key_that_is_the_right_one_is_refused() {
    let lost = Lost::new().await;
    let path = lost.path().join("named.key");
    std::fs::copy(lost.key_path(), &path).unwrap();
    std::fs::write(&path, lost.old.to_base64()).unwrap();
    let before = lost.contents().await;

    let args = ["master-key", "reset", "--discard-secrets"];
    let envs = [("TORII_MASTER_KEY_FILE", path.as_path())];
    let ran = run_with(lost.path(), &lost.db, &args, b"", &envs);

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("is the right one"), "{}", ran.stderr);
    assert_eq!(lost.contents().await, before);
}
