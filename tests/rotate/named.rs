//! With the key in a file that `TORII_MASTER_KEY_FILE` names.

use super::support::run_with;
use super::*;

const VARIABLE: &str = "TORII_MASTER_KEY_FILE";

/// `master.key` moved to a file elsewhere, and a new key beside it.
async fn named() -> (Set, tempfile::TempDir) {
    let set = Set::up().await;
    let keys = tempfile::TempDir::new().unwrap();
    std::fs::copy(set.fresh.key_path(), keys.path().join("old")).unwrap();
    std::fs::remove_file(set.fresh.key_path()).unwrap();
    MasterKey::load_or_create(&keys.path().join("new")).unwrap();
    (set, keys)
}

fn rotate_to(set: &Set, old: &Path, new: &Path) -> Ran {
    let args = [
        "master-key",
        "rotate",
        "--new-key-file",
        new.to_str().unwrap(),
    ];
    let envs = [(VARIABLE, old)];
    run_with(set.fresh.path(), &set.fresh.db, &args, b"", &envs)
}

#[tokio::test]
async fn the_files_are_only_read() {
    let (set, keys) = named().await;
    let (old, new) = (keys.path().join("old"), keys.path().join("new"));
    let before = [&old, &new].map(|path| std::fs::read(path).unwrap());

    let ran = rotate_to(&set, &old, &new);

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.contains(VARIABLE), "{}", ran.stderr);
    assert_eq!(
        [&old, &new].map(|path| std::fs::read(path).unwrap()),
        before
    );
    assert!(set.files("master.key").is_empty());
    let mut command = torii_serve(set.fresh.path());
    let served = Served::start(command.envs(set.fresh.db.envs()).env(VARIABLE, &new));
    assert_eq!(set.secret_sent(&served).await, "sk-marker-one");
}

/// As when the answer to the commit was lost.
#[tokio::test]
async fn run_again_it_says_that_it_is_done() {
    let (set, keys) = named().await;
    let (old, new) = (keys.path().join("old"), keys.path().join("new"));
    assert_eq!(rotate_to(&set, &old, &new).code, Some(0));
    let before = set.fresh.contents().await;

    let again = rotate_to(&set, &old, &new);

    assert_eq!(again.code, Some(0), "{}", again.stderr);
    assert!(again.stderr.contains("already"), "{}", again.stderr);
    assert_eq!(set.fresh.contents().await, before);
}

#[tokio::test]
async fn the_same_key_or_none_is_refused() {
    let (set, keys) = named().await;
    let (old, same) = (keys.path().join("old"), keys.path().join("same"));
    std::fs::copy(&old, &same).unwrap();
    let before = set.fresh.contents().await;

    let equal = rotate_to(&set, &old, &same);
    let missing = rotate_to(&set, &old, &keys.path().join("absent"));
    let args = ["master-key", "rotate"];
    let envs = [(VARIABLE, old.as_path())];
    let without = run_with(set.fresh.path(), &set.fresh.db, &args, b"", &envs);

    for (ran, said) in [
        (equal, "holds the same key"),
        (missing, "absent"),
        (without, "--new-key-file"),
    ] {
        assert_eq!(ran.code, Some(1), "{}", ran.stderr);
        assert!(ran.stderr.contains(said), "{said}: {}", ran.stderr);
    }
    assert_eq!(set.fresh.contents().await, before);
    assert!(set.files(COPY).is_empty());
}

/// The variable still names the old file: no key is lost, so none is to be reset.
#[tokio::test]
async fn with_the_old_key_torii_says_that_it_was_changed() {
    let (set, keys) = named().await;
    let (old, new) = (keys.path().join("old"), keys.path().join("new"));
    assert_eq!(rotate_to(&set, &old, &new).code, Some(0));
    let before = set.fresh.contents().await;
    let envs = [(VARIABLE, old.as_path())];

    for args in [
        &["serve"][..],
        &["master-key", "reset"],
        &["master-key", "reset", "--discard-secrets"],
    ] {
        let ran = run_with(set.fresh.path(), &set.fresh.db, args, b"", &envs);

        assert_eq!(ran.code, Some(1), "{args:?}: {}", ran.stderr);
        let said = ran
            .stderr
            .contains("changed with `torii master-key rotate`");
        assert!(said, "{args:?}: {}", ran.stderr);
    }
    assert_eq!(set.fresh.contents().await, before);
}

/// With it, what was sealed before the ties would open again.
#[tokio::test]
async fn the_key_from_before_is_not_taken_back() {
    let (set, keys) = named().await;
    let (old, new) = (keys.path().join("old"), keys.path().join("new"));
    assert_eq!(rotate_to(&set, &old, &new).code, Some(0));

    let back = rotate_to(&set, &new, &old);

    assert_eq!(back.code, Some(1), "{}", back.stderr);
    assert!(back.stderr.contains("had before"), "{}", back.stderr);
}
