//! The key file and the copy of the database on file systems that cannot do
//! all that is asked of them.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::{Step, faults};
use crate::Setup;
use crate::paths::Home;
use crate::reset::reset;
use crate::secret::MasterKey;
use crate::store::Store;

const NO_HARD_LINKS: [i32; 6] = [
    libc::EPERM,
    libc::ENOTSUP,
    libc::EOPNOTSUPP,
    libc::ENOSYS,
    libc::EXDEV,
    libc::EMLINK,
];
const KEY: &str = "master.key";
const COPY: &str = "gateway.db.before-reset-";

fn names(directory: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(directory).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.collect();
    names.sort_unstable();
    names
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A database with one account, and where a copy of it goes.
async fn database(home: &Path) -> (Store, PathBuf) {
    let store = Store::open(&home.join("gateway.db")).await.unwrap();
    store.add_account("prov", "one", b"sealed").await.unwrap();
    (store, home.join(format!("{COPY}1")))
}

async fn accounts_in(copy: &Path) -> usize {
    let store = Store::open(copy).await.unwrap();
    store.list_accounts(None).await.unwrap().len()
}

#[tokio::test]
async fn without_hard_links_the_key_and_the_copy_are_made_all_the_same() {
    for errno in NO_HARD_LINKS {
        let tmp = TempDir::new().unwrap();
        let (store, copy) = database(tmp.path()).await;
        faults::set(tmp.path(), "", Step::Link, errno);
        let key_path = tmp.path().join(KEY);

        let key = MasterKey::load_or_create(&key_path).unwrap();
        store.copy_to(&copy).await.unwrap();

        let loaded = MasterKey::load(&key_path).unwrap();
        assert_eq!(loaded.to_base64(), key.to_base64(), "{errno}");
        assert_eq!(mode(&key_path), 0o600);
        assert_eq!(mode(&copy), 0o600);
        assert_eq!(accounts_in(&copy).await, 1);
        let left = names(tmp.path());
        assert!(!left.iter().any(|name| name.contains(".tmp-")), "{left:?}");
    }
}

#[tokio::test]
async fn without_hard_links_nothing_is_written_over() {
    let tmp = TempDir::new().unwrap();
    let (store, copy) = database(tmp.path()).await;
    let key_path = tmp.path().join(KEY);
    let key = MasterKey::load_or_create(&key_path).unwrap();
    std::fs::write(&copy, "kept").unwrap();
    faults::set(tmp.path(), "", Step::Link, libc::EPERM);

    assert!(MasterKey::create_new(&key_path).is_err());
    let again = MasterKey::load_or_create(&key_path).unwrap();
    let copied = store.copy_to(&copy).await.unwrap_err().to_string();

    assert_eq!(again.to_base64(), key.to_base64());
    assert!(copied.contains("exists"), "{copied}");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "kept");
}

/// Only a file system that cannot link is done without: any other failure to
/// link is one.
#[tokio::test]
async fn another_failure_to_link_leaves_no_file() {
    let tmp = TempDir::new().unwrap();
    let (store, copy) = database(tmp.path()).await;
    faults::set(tmp.path(), KEY, Step::Link, libc::EIO);
    faults::set(tmp.path(), COPY, Step::Link, libc::EIO);

    assert!(MasterKey::load_or_create(&tmp.path().join(KEY)).is_err());
    assert!(store.copy_to(&copy).await.is_err());

    assert!(!tmp.path().join(KEY).exists() && !copy.exists());
}

#[tokio::test]
async fn a_file_written_in_place_is_removed_when_that_fails() {
    let tmp = TempDir::new().unwrap();
    let (store, copy) = database(tmp.path()).await;
    faults::set(tmp.path(), "", Step::Link, libc::EPERM);
    faults::set(tmp.path(), "", Step::Write, libc::ENOSPC);

    let key = MasterKey::load_or_create(&tmp.path().join(KEY));
    let copied = store.copy_to(&copy).await;

    assert!(key.is_err() && copied.is_err());
    assert!(!tmp.path().join(KEY).exists() && !copy.exists());
    let left = names(tmp.path());
    assert!(!left.iter().any(|name| name.contains(".tmp-")), "{left:?}");
}

/// On the file of the other name, and on the one written in place.
#[tokio::test]
async fn a_file_whose_permissions_cannot_be_set_is_removed_again() {
    for links in [true, false] {
        let tmp = TempDir::new().unwrap();
        let (store, copy) = database(tmp.path()).await;
        let before = names(tmp.path());
        if links {
            faults::set(tmp.path(), "", Step::Restrict, libc::EPERM);
        } else {
            faults::set(tmp.path(), "", Step::Link, libc::EPERM);
            // Only the files of the final names.
            faults::set(tmp.path(), KEY, Step::Restrict, libc::EPERM);
            faults::set(tmp.path(), COPY, Step::Restrict, libc::EPERM);
        }

        let key = MasterKey::load_or_create(&tmp.path().join(KEY));
        let copied = store.copy_to(&copy).await;

        assert!(key.is_err() && copied.is_err(), "{links}");
        assert_eq!(names(tmp.path()), before, "{links}");
    }
}

fn text<T>(result: Result<T, impl std::fmt::Display>) -> String {
    result.map(drop).unwrap_err().to_string()
}

#[tokio::test]
async fn a_file_that_could_not_be_removed_again_is_said_to_be_there() {
    let tmp = TempDir::new().unwrap();
    let (store, copy) = database(tmp.path()).await;
    faults::set(tmp.path(), "", Step::Link, libc::EPERM);
    faults::set(tmp.path(), "", Step::Write, libc::ENOSPC);
    faults::set(tmp.path(), "", Step::Remove, libc::EACCES);

    let key = text(MasterKey::load_or_create(&tmp.path().join(KEY)));
    let copied = text(store.copy_to(&copy).await);

    for (said, path) in [(key, tmp.path().join(KEY)), (copied, copy)] {
        assert!(path.exists());
        assert!(said.contains("could not be removed"), "{said}");
        assert!(said.contains(path.to_str().unwrap()), "{said}");
    }
}

#[tokio::test]
async fn a_directory_that_cannot_be_synced_is_no_error() {
    for errno in [libc::EINVAL, libc::ENOTSUP, libc::EOPNOTSUPP] {
        let tmp = TempDir::new().unwrap();
        let (store, copy) = database(tmp.path()).await;
        faults::set(tmp.path(), "", Step::SyncDirectory, errno);

        MasterKey::load_or_create(&tmp.path().join(KEY)).unwrap();
        store.copy_to(&copy).await.unwrap();

        assert!(tmp.path().join(KEY).exists() && copy.exists());
    }
}

#[tokio::test]
async fn a_failure_after_the_file_has_its_name_says_that_it_is_there() {
    let tmp = TempDir::new().unwrap();
    let (store, copy) = database(tmp.path()).await;
    faults::set(tmp.path(), "", Step::SyncDirectory, libc::EIO);

    let key = text(MasterKey::load_or_create(&tmp.path().join(KEY)));
    let copied = text(store.copy_to(&copy).await);

    for (said, path) in [(key, tmp.path().join(KEY)), (copied, copy)] {
        assert!(path.exists());
        assert!(said.contains("the file is at"), "{said}");
        assert!(said.contains(path.to_str().unwrap()), "{said}");
    }
}

/// A home whose database has a check value of a key that is lost.
async fn lost(home: &Path) {
    let (store, _) = database(home).await;
    let old = MasterKey::generate();
    let check = old.seal(b"torii master key check");
    store.keep_master_check(&check).await.unwrap();
}

async fn refusal(home: &Path) -> String {
    let dir = home.to_path_buf();
    let done = reset(Setup::at(Home { dir }), true).await;
    format!("{:#}", done.err().expect("it was reset"))
}

#[tokio::test]
async fn a_reset_says_that_the_copy_is_there() {
    let tmp = TempDir::new().unwrap();
    lost(tmp.path()).await;
    faults::set(tmp.path(), COPY, Step::SyncDirectory, libc::EIO);

    let said = refusal(tmp.path()).await;

    let copy = names(tmp.path()).into_iter().find(|n| n.starts_with(COPY));
    let copy = tmp.path().join(copy.expect("no copy"));
    assert!(said.contains("the file is at"), "{said}");
    assert!(said.contains(copy.to_str().unwrap()), "{said}");
    assert!(said.contains("not reset"), "{said}");
}

#[tokio::test]
async fn a_reset_says_that_the_new_key_is_there() {
    let tmp = TempDir::new().unwrap();
    lost(tmp.path()).await;
    faults::set(tmp.path(), KEY, Step::SyncDirectory, libc::EIO);

    let said = refusal(tmp.path()).await;

    let key = tmp.path().join(KEY);
    assert!(key.exists());
    assert!(said.contains("the file is at"), "{said}");
    assert!(said.contains(key.to_str().unwrap()), "{said}");
    assert!(said.contains("can be run again"), "{said}");
    assert!(said.contains(COPY), "{said}");
}

/// Running it again would only meet the file that is in the way.
#[tokio::test]
async fn a_reset_that_left_an_incomplete_key_says_to_remove_it_first() {
    let tmp = TempDir::new().unwrap();
    lost(tmp.path()).await;
    faults::set(tmp.path(), KEY, Step::Link, libc::EPERM);
    faults::set(tmp.path(), KEY, Step::Write, libc::ENOSPC);
    faults::set(tmp.path(), KEY, Step::Remove, libc::EACCES);

    let said = refusal(tmp.path()).await;

    let key = tmp.path().join(KEY);
    assert!(key.exists());
    let remove = format!("remove the incomplete file at {}", key.display());
    assert!(said.contains(&remove), "{said}");
    assert!(!said.contains("stays"), "{said}");
    assert!(said.contains(COPY), "{said}");
}
