//! What a reset refuses, and that a refusal or a failure changes nothing.

use std::time::{SystemTime, UNIX_EPOCH};

use torii::secret::MasterKey;

use super::common::{Served, torii_serve};
use super::support::*;

const RIGHT: &str = "this master key is the right one for this database; there is nothing to reset";

/// With a check value the key opens, or without one and a secret it opens.
#[tokio::test]
async fn the_right_key_has_nothing_to_reset() {
    for (checked, unreadable) in [(true, false), (true, true), (false, false), (false, true)] {
        let fresh = Fresh::new().await;
        let key = fresh.new_key();
        if checked {
            fresh.keep_check(&key).await;
        }
        fresh.account("prov", "one", &key.seal(b"sk-marker")).await;
        if unreadable {
            let other = MasterKey::generate();
            fresh
                .account("prov", "two", &other.seal(b"sk-marker"))
                .await;
        }
        let before = fresh.contents().await;

        for args in [&[][..], &["--discard-secrets"]] {
            let ran = fresh.reset(args);

            assert_eq!(ran.code, Some(1), "{}", ran.stderr);
            assert!(ran.stderr.contains(RIGHT), "{}", ran.stderr);
            let hint = ran.stderr.contains("torii account replace");
            assert_eq!(hint, unreadable, "{checked} {}", ran.stderr);
            assert_eq!(ran.stdout, "");
        }
        assert_eq!(fresh.contents().await, before);
        assert!(fresh.copies().is_empty());
    }
}

#[tokio::test]
async fn a_running_gateway_keeps_the_reset_out() {
    let fresh = Fresh::new().await;
    // PostgreSQL has no such lock: see `a_running_instance_cannot_undo_a_reset`.
    if fresh.db.is_postgres() {
        return;
    }
    let key = fresh.new_key();
    fresh.account("prov", "one", &key.seal(b"sk-marker")).await;
    let _served = Served::start(torii_serve(fresh.path()).envs(fresh.db.envs()));
    fresh.new_key();
    let before = fresh.contents().await;

    let ran = fresh.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    let said = "a gateway is already running";
    assert!(ran.stderr.contains(said), "{}", ran.stderr);
    assert_eq!(fresh.contents().await, before);
    assert!(fresh.copies().is_empty());
}

#[tokio::test]
async fn postgresql_without_a_key_file_is_refused() {
    let lost = Lost::new().await;
    if !lost.db.is_postgres() {
        return;
    }
    std::fs::remove_file(lost.key_path()).unwrap();
    let before = lost.contents().await;

    let ran = lost.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    let said = "make one with `torii master-key new`";
    assert!(ran.stderr.contains(said), "{}", ran.stderr);
    let service = "a file that TORII_MASTER_KEY_FILE names for the service too";
    assert!(ran.stderr.contains(service), "{}", ran.stderr);
    assert!(!ran.stderr.contains("for a new database"), "{}", ran.stderr);
    assert!(!lost.key_path().exists());
    assert_eq!(lost.contents().await, before);
}

/// The key that is named is the one the gateway is set to use, so another is
/// not taken or made in its place.
#[tokio::test]
async fn a_named_key_file_that_is_missing_is_refused() {
    let lost = Lost::new().await;
    let named = lost.path().join("elsewhere");
    let before = lost.contents().await;

    let mut command = super::common::torii(lost.path());
    command.args(["master-key", "reset", "--discard-secrets"]);
    command
        .envs(lost.db.envs())
        .env("TORII_MASTER_KEY_FILE", &named);
    command.env("HOME", lost.path());
    let output = command.output().unwrap();

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(named.to_str().unwrap()), "{stderr}");
    assert!(!named.exists());
    assert_eq!(lost.contents().await, before);
}

/// A mistaken home has no database, and none is made there.
#[tokio::test]
async fn a_database_that_is_not_there_is_not_made() {
    let fresh = Fresh::new().await;
    if fresh.db.is_postgres() {
        return;
    }
    let empty = tempfile::TempDir::new().unwrap();

    let ran = run(
        empty.path(),
        &fresh.db,
        &["master-key", "reset", "--discard-secrets"],
        b"",
    );

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("there is no database"),
        "{}",
        ran.stderr
    );
    assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_copy_is_never_written_over() {
    let lost = Lost::new().await;
    if lost.db.is_postgres() {
        return;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    // Every name the command could choose while the test runs.
    for second in now.as_secs()..now.as_secs() + 300 {
        let path = lost.path().join(format!("{COPY_PREFIX}{second}"));
        std::fs::write(path, "kept").unwrap();
    }
    let before = lost.contents().await;

    let ran = lost.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains(COPY_PREFIX), "{}", ran.stderr);
    assert!(ran.stderr.contains("exists"), "{}", ran.stderr);
    for copy in lost.copies() {
        assert_eq!(std::fs::read_to_string(copy).unwrap(), "kept");
    }
    assert_eq!(lost.contents().await, before);
}

#[tokio::test]
async fn a_reset_that_cannot_finish_changes_nothing() {
    let lost = Lost::new().await;
    // With no key file on SQLite, one is made before the database is changed.
    if !lost.db.is_postgres() {
        std::fs::remove_file(lost.key_path()).unwrap();
    }
    lost.db
        .execute(
            "CREATE TRIGGER refuse BEFORE UPDATE ON accounts
             BEGIN SELECT RAISE(FAIL, 'refused'); END;",
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE check_violation; END $$;
             CREATE TRIGGER refuse BEFORE UPDATE ON accounts
             FOR EACH ROW EXECUTE FUNCTION refuse();",
        )
        .await;
    let before = lost.contents().await;

    let ran = lost.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("cannot reset"), "{}", ran.stderr);
    assert_eq!(lost.contents().await, before);
    assert_eq!(ran.stdout, "");
    let stays = ran.stderr.contains("the new master key") && ran.stderr.contains("run");
    assert_eq!(stays, !lost.db.is_postgres(), "{}", ran.stderr);
    assert!(lost.key_path().exists());
    lost.assert_hidden(&ran).await;

    lost.db
        .execute("DROP TRIGGER refuse", "DROP TRIGGER refuse ON accounts")
        .await;
    // A copy of the failed run may have this second's name.
    for copy in lost.copies() {
        std::fs::remove_file(copy).unwrap();
    }
    let again = lost.reset(&["--discard-secrets"]);

    assert_eq!(again.code, Some(0), "{}", again.stderr);
    let key = MasterKey::load(&lost.key_path()).unwrap();
    assert!(lost.check_opens_with(&key).await);
}
