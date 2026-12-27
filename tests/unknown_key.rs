//! A database with accounts and no check value, as one upgraded from before
//! there was one: a key that opens none of them must not become its key.
//! And no gateway whose key is not the database's stores a secret.

mod common;

use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::{ANY_PORT, Served, TestDb, torii_serve};
use torii::secret::MasterKey;
use torii::store::Store;

fn put_key(home: &Path, key: &MasterKey) {
    let path = home.join("master.key");
    std::fs::write(&path, format!("{}\n", key.to_base64())).unwrap();
    std::fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
}

fn serve(home: &Path, db: &TestDb) -> Served {
    Served::start(torii_serve(home).envs(db.envs()))
}

fn torii(home: &Path, args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_torii"))
        .args(args)
        .env("TORII_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin.as_bytes()).unwrap();
    drop(input);
    child.wait_with_output().unwrap()
}

fn add(home: &Path, name: &str) -> (bool, String) {
    let ran = torii(home, &["account", "add", "prov", name], "sk-new\n");
    let said = String::from_utf8(ran.stderr).unwrap();
    (ran.status.success(), said)
}

fn ok(home: &Path, args: &[&str]) -> String {
    let ran = torii(home, args, "");
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{args:?}: {said}");
    String::from_utf8(ran.stdout).unwrap()
}

#[tokio::test]
async fn a_key_that_opens_no_account_cannot_become_the_databases_key() {
    let home = tempfile::TempDir::new().unwrap();
    let home = home.path();
    let config = format!("{ANY_PORT}\n[providers.prov]\nbase_url = \"https://example.test\"");
    std::fs::write(home.join("config.toml"), config).unwrap();
    let (right, wrong) = (MasterKey::generate(), MasterKey::generate());
    let db = TestDb::new(home).await;
    let store = db.store().await;
    let sealed = right.seal(b"sk-old");
    db.add_account("prov", "old", &sealed).await;

    put_key(home, &wrong);
    let served = serve(home, &db);
    let (added, said) = add(home, "new");

    assert!(!added, "it was added");
    assert!(said.contains("opens none of the stored accounts"), "{said}");
    assert!(said.contains("restore"), "{said}");
    assert!(!said.contains("sk-"), "{said}");
    assert_eq!(store.list_accounts(None).await.unwrap().len(), 1);
    assert_eq!(store.master_check().await.unwrap(), None);
    // Everything else goes on working.
    assert!(ok(home, &["account", "list"]).contains("unreadable"));
    ok(home, &["account", "disable", "1"]);
    ok(home, &["account", "enable", "1"]);
    ok(home, &["account", "order", "prov", "old"]);
    ok(home, &["key", "create", "caller"]);
    ok(home, &["status"]);
    ok(home, &["usage"]);
    drop(served);

    put_key(home, &right);
    let served = serve(home, &db);
    let (added, said) = add(home, "new");

    assert!(added, "{said}");
    let check = store.master_check().await.unwrap().expect("a check value");
    assert!(right.open(&check).is_ok());
    drop(served);

    put_key(home, &wrong);
    let refused = torii_serve(home)
        .envs(db.envs())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert!(!refused.status.success());
    let said = String::from_utf8(refused.stderr).unwrap();
    assert!(said.contains("not the one this database"), "{said}");
}

fn replace(home: &Path, id: &str) -> (bool, String) {
    let ran = torii(home, &["account", "replace", id], "sk-new\n");
    let said = String::from_utf8(ran.stderr).unwrap();
    (ran.status.success(), said)
}

/// Puts `key`'s check value where the database's is, as a change of its master
/// key does.
async fn take_over(db: &TestDb, key: &MasterKey) {
    let check = STANDARD.encode(key.seal(b"torii master key check"));
    let sql = format!(
        "INSERT INTO meta (name, value) VALUES ('master_check', '{check}')
         ON CONFLICT (name) DO UPDATE SET value = excluded.value"
    );
    db.execute(&sql, &sql).await;
}

/// Neither `add` nor `replace` stores anything, and each says `why`.
async fn refused(home: &Path, store: &Store, why: &str) {
    let secret = store.account_secret(1).await.unwrap();
    let count = store.list_accounts(None).await.unwrap().len();

    for (done, said) in [add(home, "more"), replace(home, "1")] {
        assert!(!done, "it was stored");
        assert!(said.contains(why), "{said}");
        assert!(!said.contains("sk-"), "{said}");
    }

    assert_eq!(store.account_secret(1).await.unwrap(), secret);
    assert_eq!(store.list_accounts(None).await.unwrap().len(), count);
}

#[tokio::test]
async fn a_secret_sealed_with_another_key_is_never_stored() {
    const UNKNOWN: &str = "opens none of the stored accounts";
    const CHANGED: &str = "the master key of this database was changed while torii was running; \
                           restart torii with the new key";
    let home = tempfile::TempDir::new().unwrap();
    let home = home.path();
    let config = format!("{ANY_PORT}\n[providers.prov]\nbase_url = \"https://example.test\"");
    std::fs::write(home.join("config.toml"), config).unwrap();
    let (right, wrong) = (MasterKey::generate(), MasterKey::generate());
    let db = TestDb::new(home).await;
    let store = db.store().await;
    let sealed = right.seal(b"sk-old");
    db.add_account("prov", "old", &sealed).await;

    // Started without a check value, which then appears.
    put_key(home, &wrong);
    let served = serve(home, &db);
    refused(home, &store, UNKNOWN).await;
    take_over(&db, &right).await;
    refused(home, &store, CHANGED).await;
    drop(served);

    // Started with the database's key, which then stops being that.
    put_key(home, &right);
    let _served = serve(home, &db);
    let (added, said) = add(home, "new");
    assert!(added, "{said}");
    take_over(&db, &wrong).await;
    refused(home, &store, CHANGED).await;
    // The same key sealed anew is another stored value too.
    take_over(&db, &right).await;
    refused(home, &store, CHANGED).await;
    let none = "DELETE FROM meta WHERE name = 'master_check'";
    db.execute(none, none).await;
    refused(home, &store, CHANGED).await;
}
