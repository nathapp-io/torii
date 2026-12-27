//! `torii master-key new`.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use super::common::{ANY_PORT, Served, TestDb, torii_serve};

/// What the command prints, run with no home directory to be had.
fn new_key() -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_torii"))
        .args(["master-key", "new"])
        .env("TORII_HOME", "not/absolute")
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    assert!(output.status.success(), "{}", text(output.stderr));
    (text(output.stdout), text(output.stderr))
}

#[test]
fn prints_only_the_key_and_a_note_beside_it() {
    let (first, note) = new_key();
    let (second, _) = new_key();

    let key = first.strip_suffix('\n').unwrap();
    assert_eq!(key.len(), 44, "{first:?}");
    assert!(!key.contains(char::is_whitespace), "{first:?}");
    assert!(note.starts_with("keep it safe; "), "{note}");
    assert!(!note.contains(key), "{note}");
    assert_ne!(first, second);
}

#[tokio::test]
async fn a_new_key_from_the_command_can_be_used() {
    let home = tempfile::TempDir::new().unwrap();
    std::fs::write(home.path().join("config.toml"), ANY_PORT).unwrap();
    let file = home.path().join("key-from-the-command");
    std::fs::write(&file, new_key().0).unwrap();
    std::fs::set_permissions(&file, Permissions::from_mode(0o440)).unwrap();
    let db = TestDb::new(home.path()).await;

    let mut command = torii_serve(home.path());
    command.envs(db.envs()).env("TORII_MASTER_KEY_FILE", &file);

    // It fails the test unless the gateway listens.
    Served::start(&mut command).stop();

    assert!(!home.path().join("master.key").exists());
    assert!(db.store().await.master_check().await.unwrap().is_some());
}
