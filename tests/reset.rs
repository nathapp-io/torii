//! `torii master-key reset`: a lost key costs the secrets and nothing else.
//! The command destroys data, so what it refuses is tested as much.

#[path = "reset/after.rs"]
mod after;
mod common;
#[path = "reset/doubt.rs"]
mod doubt;
#[path = "reset/named.rs"]
mod named;
#[path = "reset/refusals.rs"]
mod refusals;
#[path = "reset/store.rs"]
mod store;
#[path = "reset/support.rs"]
mod support;

use std::os::unix::fs::PermissionsExt;

use support::*;
use torii::secret::MasterKey;

#[tokio::test]
async fn without_the_flag_the_secrets_are_listed_and_nothing_changes() {
    let lost = Lost::new().await;
    let before = lost.contents().await;

    let ran = lost.reset(&[]);

    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(row(&ran.stdout, "one"), ["1", "prov", "one"]);
    assert_eq!(row(&ran.stdout, "two"), ["2", "other", "two"]);
    assert!(!ran.stdout.contains("bare"), "{}", ran.stdout);
    for said in [
        "nothing was changed",
        "2 secrets would be discarded",
        "torii master-key reset --discard-secrets",
        lost.key_path().to_str().unwrap(),
    ] {
        assert!(ran.stderr.contains(said), "{said}: {}", ran.stderr);
    }
    let server = ran.stderr.contains("stop every instance") && ran.stderr.contains("pg_dump");
    assert_eq!(server, lost.db.is_postgres(), "{}", ran.stderr);
    assert!(!ran.stderr.contains("damaged"), "{}", ran.stderr);
    lost.assert_hidden(&ran).await;
    assert_eq!(lost.contents().await, before);
    assert!(lost.copies().is_empty());
}

#[tokio::test]
async fn a_new_key_file_is_not_left_behind_by_a_dry_run() {
    let lost = Lost::new().await;
    if lost.db.is_postgres() {
        return;
    }
    std::fs::remove_file(lost.key_path()).unwrap();
    let before = lost.contents().await;

    let ran = lost.reset(&[]);

    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("there is no master key"),
        "{}",
        ran.stderr
    );
    assert!(!lost.key_path().exists());
    assert_eq!(lost.contents().await, before);
    assert!(lost.copies().is_empty());
}

#[tokio::test]
async fn sqlite_without_a_key_file_makes_one() {
    let lost = Lost::new().await;
    if lost.db.is_postgres() {
        return;
    }
    std::fs::remove_file(lost.key_path()).unwrap();

    let ran = lost.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let path = lost.key_path();
    assert!(ran.stderr.contains("a new master key"), "{}", ran.stderr);
    assert!(
        ran.stderr.contains(path.to_str().unwrap()),
        "{}",
        ran.stderr
    );
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let key = MasterKey::load(&path).unwrap();
    assert!(lost.check_opens_with(&key).await);
    lost.assert_hidden(&ran).await;
}

#[tokio::test]
async fn without_accounts_the_new_check_value_is_stored() {
    let fresh = Fresh::new().await;
    let old = fresh.new_key();
    fresh.keep_check(&old).await;
    let new = fresh.new_key();

    let ran = fresh.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("there were no secrets"),
        "{}",
        ran.stderr
    );
    assert_eq!(ran.stdout, "");
    assert!(fresh.check_opens_with(&new).await);
}

/// Allowed, as nothing can open it, but a copy of the database may do better.
#[tokio::test]
async fn a_damaged_check_value_can_be_reset() {
    for damaged in ["not base64!", "c2hvcnQ="] {
        let lost = Lost::new().await;
        let key = lost.new_key();
        let sql = format!("UPDATE meta SET value = '{damaged}' WHERE name = 'master_check'");
        lost.db.execute(&sql, &sql).await;

        let dry = lost.reset(&[]);
        let ran = lost.reset(&["--discard-secrets"]);

        assert_eq!(dry.code, Some(2), "{}", dry.stderr);
        assert!(dry.stderr.contains("damaged"), "{}", dry.stderr);
        assert!(dry.stderr.contains("from a copy"), "{}", dry.stderr);
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        assert!(lost.check_opens_with(&key).await);
    }
}

/// What the key at hand opens is not lost, whatever the check value says.
#[tokio::test]
async fn a_dry_run_counts_only_the_secrets_the_key_does_not_open() {
    let fresh = Fresh::new().await;
    let other = MasterKey::generate();
    fresh.keep_check(&other).await;
    let key = fresh.new_key();
    fresh.account("prov", "one", &key.seal(b"sk-marker")).await;

    let ran = fresh.reset(&[]);

    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    let said = "no secret would be discarded: this master key opens every one";
    assert!(ran.stderr.contains(said), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
}

/// Only the secrets that the key cannot open are thrown away. The others keep
/// their account as it was, disabled or not.
#[tokio::test]
async fn a_secret_the_key_opens_is_never_discarded() {
    let fresh = Fresh::new().await;
    fresh.keep_check(&MasterKey::generate()).await;
    let key = fresh.new_key();
    let other = MasterKey::generate();
    fresh.account("prov", "good", &key.seal(b"sk-marker")).await;
    fresh
        .account("prov", "gone", &other.seal(b"sk-marker"))
        .await;
    fresh.account("prov", "off", &key.seal(b"sk-marker")).await;
    fresh
        .store
        .set_account_enabled(3, false, Some("resting up"))
        .await
        .unwrap();
    let before = fresh.store.list_accounts(None).await.unwrap();
    let kept = [fresh.secret(1).await, fresh.secret(3).await];

    let dry = fresh.reset(&[]);
    let ran = fresh.reset(&["--discard-secrets"]);

    assert_eq!(dry.code, Some(2), "{}", dry.stderr);
    assert!(
        dry.stderr.contains("1 secret would be discarded"),
        "{}",
        dry.stderr
    );
    assert_eq!(row(&dry.stdout, "gone"), ["2", "prov", "gone"]);
    assert_eq!(dry.stdout.lines().count(), 2, "{}", dry.stdout);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("discarded 1 secret\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(ran.stdout, "torii account replace 2  # prov gone\n");
    let after = fresh.store.list_accounts(None).await.unwrap();
    assert_eq!([&after[0], &after[2]], [&before[0], &before[2]]);
    assert!(!after[1].enabled);
    assert!(fresh.secret(2).await.is_empty());
    assert_eq!([fresh.secret(1).await, fresh.secret(3).await], kept);
    assert!(fresh.check_opens_with(&key).await);
}

/// A damaged or foreign check value beside secrets that all open: the value is
/// all there is to repair, and it still needs the flag.
#[tokio::test]
async fn with_every_secret_open_only_the_check_value_is_stored() {
    for damaged in [true, false] {
        let fresh = Fresh::new().await;
        fresh.keep_check(&MasterKey::generate()).await;
        if damaged {
            let sql = "UPDATE meta SET value = 'c2hvcnQ=' WHERE name = 'master_check'";
            fresh.db.execute(sql, sql).await;
        }
        let key = fresh.new_key();
        fresh.account("prov", "one", &key.seal(b"sk-marker")).await;
        let before = fresh.contents().await;

        let dry = fresh.reset(&[]);
        assert_eq!(dry.code, Some(2), "{}", dry.stderr);
        assert_eq!(fresh.contents().await, before);
        let ran = fresh.reset(&["--discard-secrets"]);

        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        let said = "no secret was discarded: this master key opens every one";
        assert!(ran.stderr.contains(said), "{}", ran.stderr);
        assert_eq!(ran.stdout, "");
        assert_eq!(fresh.contents().await[1], before[1]);
        assert!(fresh.check_opens_with(&key).await);
    }
}
