//! When it may be the wrong database or key, and when the reset is cut off.

use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use torii::Setup;

use super::common::{Served, TestDb, setup, torii_serve};
use super::support::*;

/// A home of its own with a key and a link where the database would be.
#[tokio::test]
async fn a_database_that_is_a_link_is_refused() {
    let lost = Lost::new().await;
    if lost.db.is_postgres() {
        return;
    }
    let elsewhere = tempfile::TempDir::new().unwrap();
    let link = elsewhere.path().join("gateway.db");
    symlink(lost.path().join("gateway.db"), link).unwrap();
    std::fs::copy(lost.key_path(), elsewhere.path().join("master.key")).unwrap();
    let before = lost.contents().await;

    let args = ["master-key", "reset", "--discard-secrets"];
    let ran = run(elsewhere.path(), &lost.db, &args, b"");

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    for said in ["symbolic link", "stop torii", "-wal and -shm"] {
        assert!(ran.stderr.contains(said), "{said}: {}", ran.stderr);
    }
    assert!(!ran.stderr.contains("TORII_HOME"), "{}", ran.stderr);
    assert_eq!(lost.contents().await, before);
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 2);
}

#[tokio::test]
async fn a_server_database_without_torii_tables_is_left_alone() {
    let home = tempfile::TempDir::new().unwrap();
    let db = TestDb::new(home.path()).await;
    if !db.is_postgres() {
        return;
    }
    let mut key = std::fs::File::options();
    key.write(true).create_new(true).mode(0o600);
    let key = key.open(home.path().join("master.key")).unwrap();
    std::io::Write::write_all(&mut &key, &[7; 32]).unwrap();

    for args in [&[][..], &["--discard-secrets"]] {
        let args = [&["master-key", "reset"][..], args].concat();
        let ran = run(home.path(), &db, &args, b"");

        assert_eq!(ran.code, Some(1), "{}", ran.stderr);
        assert!(
            ran.stderr.contains("none of torii's tables"),
            "{}",
            ran.stderr
        );
        assert!(ran.stderr.contains("the service"), "{}", ran.stderr);
    }
    let tables = "SELECT tablename FROM pg_tables WHERE schemaname = current_schema()";
    assert!(db.rows(tables).await.is_empty());
}

#[tokio::test]
async fn a_key_file_that_links_to_nothing_is_refused_before_any_copy() {
    let lost = Lost::new().await;
    std::fs::remove_file(lost.key_path()).unwrap();
    symlink(lost.path().join("nowhere"), lost.key_path()).unwrap();
    let before = lost.contents().await;

    let ran = lost.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains("symbolic link"), "{}", ran.stderr);
    assert_eq!(lost.contents().await, before);
    assert!(lost.copies().is_empty());
}

/// Killed by the file size limit while it writes the copy: what is left is not
/// taken for a copy, and does not stand in the way of the next run.
#[tokio::test]
async fn a_copy_that_was_cut_off_is_not_named_as_one() {
    let lost = Lost::new().await;
    if lost.db.is_postgres() {
        return;
    }
    lost.account("prov", "big", &vec![7; 4 << 20]).await;
    let before = lost.contents().await;

    let status = Command::new("sh")
        .args(["-c", "ulimit -f 1024; exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_torii"))
        .args(["master-key", "reset", "--discard-secrets"])
        .env("TORII_HOME", lost.path())
        .env("HOME", lost.path())
        .env_remove("TORII_DATABASE_URL")
        .env_remove("TORII_DATABASE_URL_FILE")
        .env_remove("TORII_MASTER_KEY_FILE")
        .status()
        .unwrap();

    assert_eq!(status.code(), None, "it was not cut off: {status}");
    assert!(lost.copies().is_empty(), "{:?}", lost.copies());
    assert_eq!(lost.contents().await, before);
    let again = lost.reset(&["--discard-secrets"]);
    assert_eq!(again.code, Some(0), "{}", again.stderr);
    assert_eq!(lost.copies().len(), 1);
}

/// The commit is held by a trigger that runs at its end, and the path to the
/// server is cut while it waits.
#[tokio::test]
async fn a_commit_without_an_answer_may_have_happened() {
    let lost = Lost::new().await;
    let Some((host, port)) = lost.db.server_address() else {
        return;
    };
    let mut server = tokio::net::lookup_host((host, port)).await.unwrap();
    let link = super::common::Link::start(server.next().unwrap()).await;
    let lock = rand::random::<u16>();
    let sql = format!(
        "CREATE FUNCTION wait() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN PERFORM pg_advisory_xact_lock(7, {lock}); RETURN NULL; END $$;
         CREATE CONSTRAINT TRIGGER wait AFTER UPDATE ON accounts
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION wait();"
    );
    lost.db.execute(&sql, &sql).await;
    let mut held = lost.db.hold_writes("ledger").await;
    held.execute(&format!("SELECT pg_advisory_xact_lock(7, {lock})"))
        .await;
    let through = Setup {
        database: lost.db.target_through(link.address()),
        ..setup(lost.path(), &lost.db)
    };
    let waiting = format!(
        "SELECT COUNT(*) FROM pg_locks WHERE NOT granted AND locktype = 'advisory'
         AND classid = 7 AND objid = {lock}"
    );
    let cut = async {
        let waited = async {
            while lost.db.rows(&waiting).await[0][0].int() < Some(1) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let waited = tokio::time::timeout(Duration::from_secs(30), waited).await;
        waited.expect("no commit waits");
        link.cut();
    };

    let (reset, ()) = tokio::join!(torii::reset::reset(through, true), cut);

    let error = format!("{:#}", reset.err().expect("it was answered"));
    assert!(error.contains("may have happened"), "{error}");
    assert!(error.contains("run the command again"), "{error}");
    // The server, which did not notice, finishes what it was doing.
    held.release().await;
    let done = async {
        while lost.contents().await[1]
            .iter()
            .any(|row| row[6].int() == Some(1))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let done = tokio::time::timeout(Duration::from_secs(30), done).await;
    done.expect("the commit was lost");
    let again = lost.reset(&[]);
    assert_eq!(again.code, Some(1), "{}", again.stderr);
    assert!(
        again.stderr.contains("is the right one"),
        "{}",
        again.stderr
    );
}

/// The home named in the message is the service's, not any that would do.
#[tokio::test]
async fn a_relative_home_is_answered_with_the_services() {
    let home = torii::paths::Home { dir: "rel".into() };

    let refused = torii::reset::reset(Setup::at(home), true).await;

    let said = format!("{:#}", refused.err().expect("it was reset"));
    assert!(said.contains("the home the service uses"), "{said}");
}

/// Only files of this code's own temporary names, and only in the home.
#[tokio::test]
async fn a_reset_removes_leftover_temporary_files() {
    let lost = Lost::new().await;
    let left = Leftovers::in_home(lost.path());

    let dry = lost.reset(&[]);
    left.assert_kept();
    let ran = lost.reset(&["--discard-secrets"]);

    assert_eq!(dry.code, Some(2), "{}", dry.stderr);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    left.assert_removed();
}

#[tokio::test]
async fn a_start_removes_leftover_temporary_files() {
    let fresh = Fresh::new().await;
    fresh.new_key();
    let left = Leftovers::in_home(fresh.path());

    let mut served = Served::start(torii_serve(fresh.path()).envs(fresh.db.envs()));
    served.stop();

    left.assert_removed();
}

/// On a server a reset may run beside a gateway of the same home, which may be
/// writing one of these files.
#[tokio::test]
async fn a_reset_leaves_the_files_of_a_running_gateway() {
    let fresh = Fresh::new().await;
    if !fresh.db.is_postgres() {
        return;
    }
    fresh.new_key();
    let _served = Served::start(torii_serve(fresh.path()).envs(fresh.db.envs()));
    let left = Leftovers::in_home(fresh.path());
    fresh.new_key();

    let ran = fresh.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    left.assert_kept();
}

const RANDOM: &str = "0123456789abcdef0123456789abcdef";

/// Files a killed process leaves, and others that only look like them.
struct Leftovers {
    ours: Vec<PathBuf>,
    others: Vec<PathBuf>,
    _outside: tempfile::TempDir,
}

impl Leftovers {
    fn in_home(home: &Path) -> Leftovers {
        let ours = [
            format!(".master.key.tmp-{RANDOM}"),
            format!(".gateway.db.before-reset-17.tmp-{RANDOM}"),
            format!(".gateway.db.before-reset-17.tmp-{RANDOM}-journal"),
            format!(".gateway.db.before-rotate-17.tmp-{RANDOM}"),
            format!(".master.key.new.tmp-{RANDOM}"),
            format!(".master.key.before-rotate-17.tmp-{RANDOM}"),
        ];
        let others = [
            format!(".master.key.tmp-{}", &RANDOM[1..]),
            // Not the same letters as above, which some file systems would not tell apart.
            format!(".master.key.tmp-{}", "F".repeat(32)),
            format!(".master.key.tmp-{RANDOM}.bak"),
            format!("master.key.tmp-{RANDOM}"),
            format!(".other.tmp-{RANDOM}"),
            format!(".gateway.db.before-reset-.tmp-{RANDOM}"),
            format!(".master.key.before-rotate-.tmp-{RANDOM}"),
            "gateway.db.before-reset-17".to_string(),
        ];
        let ours = ours.map(|name| home.join(name)).to_vec();
        let mut others = others.map(|name| home.join(name)).to_vec();
        for path in ours.iter().chain(&others) {
            std::fs::write(path, "left").unwrap();
        }
        // A directory and a link of a matching name, and a file elsewhere.
        let directory = home.join(format!(".master.key.tmp-{}", "a".repeat(32)));
        std::fs::create_dir(&directory).unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        let elsewhere = outside.path().join(format!(".master.key.tmp-{RANDOM}"));
        std::fs::write(&elsewhere, "left").unwrap();
        let link = home.join(format!(".master.key.tmp-{}", "b".repeat(32)));
        symlink(&elsewhere, &link).unwrap();
        others.extend([directory, elsewhere, link]);
        Leftovers {
            ours,
            others,
            _outside: outside,
        }
    }

    fn assert_kept(&self) {
        for path in self.ours.iter().chain(&self.others) {
            assert!(path.symlink_metadata().is_ok(), "{}", path.display());
        }
    }

    fn assert_removed(&self) {
        for path in &self.ours {
            assert!(path.symlink_metadata().is_err(), "{}", path.display());
        }
        for path in &self.others {
            assert!(path.symlink_metadata().is_ok(), "{}", path.display());
        }
    }
}
