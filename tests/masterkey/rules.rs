//! The rules about the master key at start, one test for each. A start that is
//! permitted is one where `serve`, told to stop at once, ends without an error.

use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::subscriber::NoSubscriber;

use torii::secret::MasterKey;
use torii::store::Store;
use torii::{Setup, serve};

use super::common::{TestDb, setup};

const CHECK: &[u8] = b"torii master key check";
const WRONG: &str = "the master key is not the one this database was set up with";
const IF_LOST: &str = "; if that key is lost, see torii master-key reset";

/// A home with a config, and its database.
async fn home() -> (tempfile::TempDir, TestDb) {
    let home = tempfile::TempDir::new().unwrap();
    std::fs::write(home.path().join("config.toml"), "listen = \"127.0.0.1:0\"").unwrap();
    let db = TestDb::new(home.path()).await;
    (home, db)
}

/// A new key, written to `path` as `torii master-key new` prints it.
fn new_key(path: &Path) -> MasterKey {
    let key = MasterKey::generate();
    std::fs::write(path, format!("{}\n", key.to_base64())).unwrap();
    std::fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
    key
}

fn opens(key: &MasterKey, check: &[u8]) -> bool {
    key.open(check).is_ok_and(|plain| *plain == CHECK)
}

async fn stored(store: &Store) -> Option<Vec<u8>> {
    store.master_check().await.unwrap()
}

/// The error `serve` ends with, or none when it started.
async fn refusal(setup: Setup) -> Option<String> {
    let served = tokio::time::timeout(Duration::from_secs(60), serve(setup, async {}));
    let served = served.await.expect("serve did not end");
    served.err().map(|error| format!("{error:#}"))
}

async fn start(home: &Path, db: &TestDb) -> Option<String> {
    refusal(setup(home, db)).await
}

async fn add_account(db: &TestDb, name: &str, key: &MasterKey) {
    let sealed = key.seal(b"sk-marker");
    db.add_account("prov", name, &sealed).await;
}

#[tokio::test]
async fn a_named_key_file_that_is_missing_refuses_the_start() {
    let (home, db) = home().await;
    // Not to be fallen back on.
    new_key(&home.path().join("master.key"));
    let named = home.path().join("elsewhere");

    let error = refusal(Setup {
        master_key_file: Some(named.clone()),
        ..setup(home.path(), &db)
    })
    .await
    .expect("it started");

    assert!(error.contains(named.to_str().unwrap()), "{error}");
    let pointer = "restore it, or see `torii master-key reset` if it is lost";
    assert!(error.ends_with(pointer), "{error}");
    assert!(!named.exists());
    assert_eq!(stored(&db.store().await).await, None);
}

#[tokio::test]
async fn postgresql_without_a_key_file_refuses_the_start() {
    let (home, db) = home().await;
    if !db.is_postgres() {
        return;
    }
    let store = db.store().await;
    let path = home.path().join("master.key");

    let empty = start(home.path(), &db).await.expect("it started");
    add_account(&db, "one", &MasterKey::generate()).await;
    let used = start(home.path(), &db).await.expect("it started");

    for error in [empty, used] {
        assert!(error.contains("torii master-key new"), "{error}");
        assert!(error.contains("see `torii master-key reset`"), "{error}");
        assert!(error.contains(path.to_str().unwrap()), "{error}");
    }
    assert!(!path.exists());
    assert_eq!(stored(&store).await, None);
}

#[tokio::test]
async fn sqlite_without_a_key_or_accounts_makes_a_key() {
    let (home, _) = home().await;
    let db = TestDb::sqlite(home.path());
    let path = home.path().join("master.key");

    assert_eq!(start(home.path(), &db).await, None);

    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let key = MasterKey::load(&path).unwrap();
    assert!(opens(&key, &stored(&db.store().await).await.unwrap()));
}

#[tokio::test]
async fn the_key_that_opens_the_check_value_starts() {
    let (home, db) = home().await;
    let key = new_key(&home.path().join("master.key"));
    let store = db.store().await;
    assert_eq!(start(home.path(), &db).await, None);
    add_account(&db, "one", &key).await;
    let before = stored(&store).await;

    assert_eq!(start(home.path(), &db).await, None);

    assert!(before.is_some());
    assert_eq!(stored(&store).await, before);
}

#[tokio::test]
async fn sqlite_without_accounts_takes_another_key() {
    let (home, _) = home().await;
    let db = TestDb::sqlite(home.path());
    let path = home.path().join("master.key");
    let old = new_key(&path);
    assert_eq!(start(home.path(), &db).await, None);
    let new = new_key(&path);

    assert_eq!(start(home.path(), &db).await, None);

    let check = stored(&db.store().await).await.unwrap();
    assert!(opens(&new, &check) && !opens(&old, &check));
}

/// On SQLite only once there is an account; on PostgreSQL also before, as
/// another instance may be using the database.
#[tokio::test]
async fn another_key_than_the_one_set_up_with_refuses_the_start() {
    let (home, db) = home().await;
    let path = home.path().join("master.key");
    let old = new_key(&path);
    assert_eq!(start(home.path(), &db).await, None);
    let store = db.store().await;
    let before = stored(&store).await;
    new_key(&path);
    let expected = format!("{WRONG} (read from {}){IF_LOST}", path.display());

    if db.is_postgres() {
        assert_eq!(start(home.path(), &db).await, Some(expected.clone()));
    }
    add_account(&db, "one", &old).await;
    assert_eq!(start(home.path(), &db).await, Some(expected));

    assert_eq!(stored(&store).await, before);
}

#[tokio::test]
async fn a_database_without_a_check_value_gets_one_from_a_key_that_fits_it() {
    for accounts in [false, true] {
        let (home, db) = home().await;
        let key = new_key(&home.path().join("master.key"));
        let store = db.store().await;
        if accounts {
            // One that opens is enough.
            add_account(&db, "one", &key).await;
            add_account(&db, "two", &MasterKey::generate()).await;
        }

        assert_eq!(start(home.path(), &db).await, None, "{accounts}");

        assert!(opens(&key, &stored(&store).await.unwrap()), "{accounts}");
    }
}

#[tokio::test]
async fn a_damaged_check_value_is_not_blamed_on_the_key() {
    // Not base64, and too short to be anything sealed.
    for damaged in ["not base64!", "c2hvcnQ="] {
        let (home, db) = home().await;
        let key = new_key(&home.path().join("master.key"));
        assert_eq!(start(home.path(), &db).await, None);
        // With an account, so that SQLite does not store another.
        add_account(&db, "one", &key).await;
        let sql = format!("UPDATE meta SET value = '{damaged}' WHERE name = 'master_check'");
        db.execute(&sql, &sql).await;

        let error = start(home.path(), &db).await.expect("it started");

        assert!(error.contains("check value"), "{error}");
        assert!(error.contains("damaged"), "{error}");
        assert!(!error.contains(WRONG), "{error}");
    }
}

#[tokio::test]
async fn one_damaged_account_beside_others_does_not_stop_the_start() {
    let (home, db) = home().await;
    let key = new_key(&home.path().join("master.key"));
    assert_eq!(start(home.path(), &db).await, None);
    let store = db.store().await;
    add_account(&db, "one", &key).await;
    db.add_account("prov", "two", b"damaged").await;
    let before = stored(&store).await;

    assert_eq!(start(home.path(), &db).await, None);

    assert!(before.is_some());
    assert_eq!(stored(&store).await, before);
}

/// An account without a secret says nothing about the key, so it does not
/// make up for one that the key does not open.
#[tokio::test]
async fn an_empty_secret_beside_one_that_does_not_open_keeps_no_check_value() {
    let (home, db) = home().await;
    new_key(&home.path().join("master.key"));
    let store = db.store().await;
    db.add_account("prov", "bare", b"").await;
    add_account(&db, "one", &MasterKey::generate()).await;

    assert_eq!(start(home.path(), &db).await, None);

    assert!(stored(&store).await.is_none());
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_key_that_opens_no_account_starts_with_a_warning_and_is_not_kept() {
    let (home, db) = home().await;
    new_key(&home.path().join("master.key"));
    let store = db.store().await;
    add_account(&db, "one", &MasterKey::generate()).await;
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // thread could be cached as disabled; a second one prevents that.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);

    assert_eq!(start(home.path(), &db).await, None);

    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(
        log.contains("some stored secrets could not be opened count=1"),
        "{log}"
    );
    assert_eq!(stored(&store).await, None);
}

/// Both are held where they store their check value, so that both have seen
/// that there is none.
#[tokio::test]
async fn two_instances_with_different_new_keys() {
    let (first, db) = home().await;
    if !db.is_postgres() {
        return;
    }
    let (second, _) = home().await;
    let paths: [PathBuf; 2] = [first.path(), second.path()].map(|home| home.join("master.key"));
    let keys = paths.each_ref().map(|path| new_key(path));
    let store = db.store().await;
    let held = db.hold_writes("meta").await;
    let release = async {
        db.until_waiting("meta", 2).await;
        held.release().await;
    };

    let (one, two, ()) = tokio::join!(start(first.path(), &db), start(second.path(), &db), release);

    let check = stored(&store).await.unwrap();
    let results = [one, two];
    for ((key, result), path) in keys.iter().zip(&results).zip(&paths) {
        let expected = (!opens(key, &check))
            .then(|| format!("{WRONG} (read from {}){IF_LOST}", path.display()));
        assert_eq!(*result, expected);
    }
    assert_eq!(results.iter().filter(|result| result.is_none()).count(), 1);
}

/// Another instance sets the database up and adds an account while this one
/// reads the accounts, which it does not open.
#[tokio::test]
async fn an_instance_set_up_meanwhile_by_another_is_noticed() {
    let (home, db) = home().await;
    if !db.is_postgres() {
        return;
    }
    let path = home.path().join("master.key");
    new_key(&path);
    let other = MasterKey::generate();
    let store = db.store().await;
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let check = base64::Engine::encode(&base64::prelude::BASE64_STANDARD, other.seal(CHECK));
    let sql = format!(
        "INSERT INTO meta (name, value) VALUES ('master_check', '{check}');
         INSERT INTO accounts (provider, name, kind, secret, position)
         VALUES ('prov', 'one', 'api_key', decode('{}', 'hex'), 0)",
        hex(&other.seal(b"sk-marker"))
    );
    let mut held = db.hold_accounts().await;
    let meanwhile = async {
        db.until_waiting("accounts", 1).await;
        held.execute(&sql).await;
        held.commit().await;
    };

    let (result, ()) = tokio::join!(start(home.path(), &db), meanwhile);

    let expected = format!("{WRONG} (read from {}){IF_LOST}", path.display());
    assert_eq!(result, Some(expected));
    assert!(opens(&other, &stored(&store).await.unwrap()));
}

/// What the rules rest on: the first check value stays, and it gives way only
/// while there are no accounts.
#[tokio::test]
async fn the_first_check_value_is_kept() {
    let (_home, db) = home().await;
    let (first, second) = (db.store().await, db.store().await);
    assert_eq!(stored(&first).await, None);

    assert_eq!(first.keep_master_check(b"one").await.unwrap(), b"one");
    assert_eq!(second.keep_master_check(b"two").await.unwrap(), b"one");
    second.replace_master_check(b"three").await.unwrap();
    assert_eq!(stored(&first).await.unwrap(), b"three");
    add_account(&db, "one", &MasterKey::generate()).await;
    second.replace_master_check(b"four").await.unwrap();

    assert_eq!(stored(&first).await.unwrap(), b"three");
}
