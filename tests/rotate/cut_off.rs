//! A rotation that ended half-way, by what it had done until then.

use super::*;

/// The home as it is when the database has the new key and the files do not:
/// the new key still waits. `keep` says whether the old one is there twice.
async fn before_the_files(keep: bool) -> Set {
    let set = Set::up().await;
    assert_eq!(set.rotate().code, Some(0));
    let kept = set.files(KEPT).remove(0);
    std::fs::rename(set.fresh.key_path(), set.file("master.key.new")).unwrap();
    std::fs::copy(&kept, set.fresh.key_path()).unwrap();
    if !keep {
        std::fs::remove_file(kept).unwrap();
    }
    set
}

async fn assert_finished(set: &Set) {
    assert!(set.files("master.key.new").is_empty());
    let kept = set.files(KEPT);
    assert_eq!(kept.len(), 1);
    let old = MasterKey::load(&kept[0]).unwrap();
    assert_eq!(old.to_base64(), set.old.to_base64());
    assert!(set.sealer(&set.fresh.key_path()).await.is_some());
}

#[tokio::test]
async fn the_next_start_puts_the_new_key_in_its_place() {
    for keep in [true, false] {
        let set = before_the_files(keep).await;

        let served = set.serve();

        assert_finished(&set).await;
        assert_eq!(set.secret_sent(&served).await, "sk-marker-one");
    }
}

#[tokio::test]
async fn so_does_running_it_again_without_a_second_rotation() {
    let set = before_the_files(true).await;
    let before = set.fresh.contents().await;

    let ran = set.rotate();

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.contains("already"), "{}", ran.stderr);
    assert_finished(&set).await;
    assert_eq!(set.fresh.contents().await, before);
}

/// The new key waits, and the database still has the old one.
#[tokio::test]
async fn before_the_database_changed_torii_starts_as_before() {
    let set = Set::up().await;
    let waiting = set.file("master.key.new");
    let new = MasterKey::load_or_create(&waiting).unwrap();

    let mut served = set.serve();

    assert_eq!(set.secret_sent(&served).await, "sk-marker-one");
    assert!(served.stop().contains("cut off before it changed anything"));
    assert!(waiting.exists());
    // Run again, it takes the key that waits.
    let ran = set.rotate();
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let key = MasterKey::load(&set.fresh.key_path()).unwrap();
    assert_eq!(key.to_base64(), new.to_base64());
    assert_finished(&set).await;
}

/// A backup must not pair the database with the key from before.
#[tokio::test]
async fn a_backup_with_the_key_is_refused_until_it_is_finished() {
    let set = before_the_files(true).await;
    if set.fresh.db.is_postgres() {
        return;
    }
    let into = tempfile::TempDir::new().unwrap();
    let args = ["backup", into.path().to_str().unwrap(), "--with-master-key"];

    let refused = set.run(&args, b"");

    assert_eq!(refused.code, Some(1));
    let said = "the master key is not the one of the database";
    assert!(refused.stderr.contains(said), "{}", refused.stderr);
    assert_eq!(std::fs::read_dir(into.path()).unwrap().count(), 0);
    drop(set.serve());
    set.done(&args, b"");
}
