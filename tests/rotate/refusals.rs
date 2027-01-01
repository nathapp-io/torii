//! What a rotation refuses, and that it then leaves all as it was.

use torii::store::StoreError;

use super::*;

/// The names and contents of the key files and copies.
fn kept(set: &Set) -> Vec<(PathBuf, Vec<u8>)> {
    let paths = [set.files("master.key"), set.files(COPY)].concat();
    let mut found: Vec<_> = paths
        .into_iter()
        .map(|path| (path.clone(), std::fs::read(path).unwrap()))
        .collect();
    found.sort();
    found
}

async fn assert_refused(set: &Set, said: &str) {
    let before = (set.fresh.contents().await, kept(set));

    let ran = set.rotate();

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(ran.stderr.contains(said), "{said}: {}", ran.stderr);
    set.fresh.assert_hidden(&ran).await;
    assert_eq!((set.fresh.contents().await, kept(set)), before);
}

#[tokio::test]
async fn while_torii_runs() {
    let set = Set::up().await;
    let _served = set.serve();

    assert_refused(&set, "a gateway is already running").await;
}

#[tokio::test]
async fn while_a_secret_does_not_open() {
    let set = Set::up().await;
    set.fresh.account("prov", "bad", b"damaged").await;
    let id = set.fresh.store.list_accounts(None).await.unwrap()[2].id;

    assert_refused(&set, &format!("cannot be opened: {id};")).await;
}

/// An account without a secret has none to lose.
#[tokio::test]
async fn but_not_for_an_account_without_a_secret() {
    let set = Set::up().await;
    set.fresh.account("prov", "bare", b"").await;

    let ran = set.rotate();

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
}

#[tokio::test]
async fn with_another_key_than_the_databases() {
    let set = Set::up().await;
    set.fresh.new_key();

    assert_refused(
        &set,
        "the master key is not the one this database was set up with",
    )
    .await;
}

#[tokio::test]
async fn with_a_key_behind_a_link() {
    let set = Set::up().await;
    let elsewhere = set.file("elsewhere");
    std::fs::rename(set.fresh.key_path(), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, set.fresh.key_path()).unwrap();

    assert_refused(&set, "is a symbolic link").await;
}

#[tokio::test]
async fn with_a_waiting_key_that_cannot_be_read() {
    let set = Set::up().await;
    let waiting = set.file("master.key.new");
    std::fs::copy(set.fresh.key_path(), &waiting).unwrap();
    std::fs::write(&waiting, "half").unwrap();

    assert_refused(&set, &format!("remove {}", waiting.display())).await;
}

#[tokio::test]
async fn a_database_that_remembers_no_key() {
    let fresh = Fresh::new().await;
    fresh.new_key();

    let ran = run(fresh.path(), &fresh.db, &["master-key", "rotate"], b"");

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("start torii on it once"),
        "{}",
        ran.stderr
    );
}

#[tokio::test]
async fn a_new_key_file_for_the_key_in_the_home() {
    let set = Set::up().await;
    let args = ["master-key", "rotate", "--new-key-file", "/absent"];

    let ran = set.run(&args, b"");

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("TORII_MASTER_KEY_FILE"),
        "{}",
        ran.stderr
    );
}

/// Of two at once on a server, the second has judged a key that is gone.
#[tokio::test]
async fn a_second_one_at_the_same_time() {
    let fresh = Fresh::new().await;
    fresh.store.keep_master_check(b"now").await.unwrap();
    fresh.account("prov", "one", b"sealed").await;
    let before = fresh.contents().await;
    let reseal = |_: &_, _: &[u8]| Some(b"new".to_vec());

    let late = fresh
        .store
        .rotate_master_key(b"new", b"before", reseal)
        .await;
    let unopened = fresh
        .store
        .rotate_master_key(b"new", b"now", |_, _| None)
        .await;

    assert!(matches!(late, Err(StoreError::MasterKeyChanged)));
    assert!(matches!(unopened, Err(StoreError::SecretUnopened(1))));
    assert_eq!(fresh.contents().await, before);
}
