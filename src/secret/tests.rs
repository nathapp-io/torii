use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use tempfile::TempDir;

fn key_in(dir: &TempDir) -> MasterKey {
    MasterKey::load_or_create(&dir.path().join("m.key")).unwrap()
}

#[test]
fn seal_round_trips_and_differs_each_time() {
    let tmp = TempDir::new().unwrap();
    let k = key_in(&tmp);

    let a = k.seal(b"sk-real");
    let b = k.seal(b"sk-real");

    assert_ne!(a, b);
    assert_eq!(k.open(&a).unwrap(), b"sk-real");
    assert_eq!(k.open(&b).unwrap(), b"sk-real");
}

#[test]
fn tampered_ciphertext_is_rejected() {
    let tmp = TempDir::new().unwrap();
    let k = key_in(&tmp);
    let sealed = k.seal(b"sk-real");

    for index in [0, sealed.len() - 1] {
        let mut tampered = sealed.clone();
        tampered[index] ^= 1;
        assert!(matches!(k.open(&tampered), Err(SecretError::Unsealable)));
    }
    assert!(matches!(k.open(b"short"), Err(SecretError::Unsealable)));
}

#[test]
fn key_file_is_0600_and_reused() {
    let tmp = TempDir::new().unwrap();
    let sealed = key_in(&tmp).seal(b"sk-real");

    let mode = std::fs::metadata(tmp.path().join("m.key"))
        .unwrap()
        .permissions()
        .mode();

    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(key_in(&tmp).open(&sealed).unwrap(), b"sk-real");
}

#[test]
fn key_file_access() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("m.key");
    key_in(&tmp);
    let with_mode = |mode| {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        MasterKey::load(&path)
    };

    // A container's mounted secret is readable by a group.
    for mode in [0o600, 0o400, 0o440, 0o640] {
        assert!(with_mode(mode).is_ok(), "{mode:o}");
    }
    for mode in [0o644, 0o604, 0o660, 0o620] {
        let result = with_mode(mode);
        assert!(
            matches!(result, Err(SecretError::Permissions { .. })),
            "{mode:o}"
        );
    }
}

/// The key that reads `content` from a file.
fn read(content: &[u8]) -> Result<MasterKey, SecretError> {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), content).unwrap();
    MasterKey::load(file.path())
}

#[test]
fn key_file_may_be_raw_or_base64() {
    // Raw bytes that are also valid text, and as base64 another length.
    for raw in [[0xa7; 32], *b"abcdefghijklmnopqrstuvwxyzABCDEF"] {
        let sealed = MasterKey(raw).seal(b"sk-real");
        let text = MasterKey(raw).to_base64();
        assert_eq!(text.len(), 44);
        let lines = format!("{text}\n");
        let windows = format!("  {text}\r\n");

        for content in [
            &raw[..],
            text.as_bytes(),
            lines.as_bytes(),
            windows.as_bytes(),
        ] {
            let key = read(content).unwrap();
            assert_eq!(key.open(&sealed).unwrap(), b"sk-real");
        }
    }
}

#[test]
fn a_key_file_with_bad_content_is_reported_by_kind_only() {
    let short = "c2hvcnQtc2VjcmV0LW1hcmtlcg==";
    let long = "A".repeat(4000);
    for content in [b"".as_slice(), short.as_bytes(), long.as_bytes()] {
        let error = read(content).err().unwrap();
        assert!(matches!(error, SecretError::Length { .. }), "{error:?}");
    }
    for content in ["not-base64-marker!", "c2VjcmV0LW1hcmtlcg"] {
        let error = read(content.as_bytes()).err().unwrap();
        assert!(matches!(error, SecretError::Format { .. }), "{error:?}");
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(content), "{shown}");
    }
}

#[test]
fn refuses_key_file_of_the_wrong_length() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("m.key");
    key_in(&tmp);

    for length in [31, 33] {
        std::fs::write(&path, vec![7u8; length]).unwrap();
        let result = MasterKey::load_or_create(&path);
        assert!(matches!(result, Err(SecretError::Length { .. })));
    }
}

/// `load` on another thread, so that one that hangs fails the test.
fn load_in_time(path: PathBuf) -> Result<MasterKey, SecretError> {
    let (done, loaded) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(MasterKey::load(&path)));
    let loaded = loaded.recv_timeout(Duration::from_secs(30));
    loaded.expect("opening the key file hangs")
}

#[test]
fn a_directory_or_a_pipe_is_refused_at_once() {
    let tmp = TempDir::new().unwrap();
    let pipe = tmp.path().join("pipe");
    let made = Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(&pipe)
        .status();
    assert!(made.unwrap().success());

    for path in [tmp.path().to_path_buf(), pipe] {
        let error = load_in_time(path.clone()).err().unwrap();

        assert!(matches!(error, SecretError::NotAFile { .. }), "{error:?}");
        assert!(
            error.to_string().contains(path.to_str().unwrap()),
            "{error}"
        );
    }
}

/// How a container mounts a secret.
#[test]
fn a_symbolic_link_to_a_key_file_is_followed() {
    let tmp = TempDir::new().unwrap();
    let sealed = key_in(&tmp).seal(b"sk-real");
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(tmp.path().join("m.key"), &link).unwrap();

    let key = MasterKey::load(&link).unwrap();

    assert_eq!(key.open(&sealed).unwrap(), b"sk-real");
}

#[test]
fn a_key_given_in_place_of_its_path_is_not_shown() {
    // Its base64 is full of "/", as a path is.
    for raw in [[0xff; 32], [7; 32]] {
        let text = MasterKey(raw).to_base64();

        let bare = text.trim_end_matches('=').to_string();
        let url_safe = URL_SAFE.encode(raw);
        for given in [
            text.clone(),
            format!(" {text}\n"),
            bare.clone(),
            url_safe.clone(),
            url_safe.trim_end_matches('=').to_string(),
            format!("\"{text}\""),
            format!("'{bare}'"),
            format!(" \"{url_safe}\"\n"),
            format!("\" {text} \""),
        ] {
            let error = load_in_time(given.into()).err().unwrap();
            let shown = format!("{error} {error:?}");
            assert!(matches!(error, SecretError::KeyAsPath), "{error:?}");
            assert!(!shown.contains(&text[..20]), "{shown}");
            assert!(!shown.contains(&url_safe[..20]), "{shown}");
        }
    }
}

#[test]
fn url_safe_and_broken_up_base64_are_a_format_error() {
    let raw = [0xfb; 32];
    let text = MasterKey(raw).to_base64();
    let url_safe = URL_SAFE.encode(raw);
    assert_ne!(text, url_safe);
    let spaced = format!("{} {}", &text[..22], &text[22..]);
    let wrapped = format!("{}\n{}\n", &text[..22], &text[22..]);

    for content in [url_safe, spaced, wrapped] {
        let error = read(content.as_bytes()).err().unwrap();
        assert!(matches!(error, SecretError::Format { .. }), "{error:?}");
    }
}

/// Only what reads as 32 bytes is taken for a key.
#[test]
fn a_path_that_is_no_key_is_shown() {
    for path in ["/absent/master.key", "\"/absent/master.key\"", "c2hvcnQ="] {
        let error = load_in_time(path.into()).err().unwrap();
        assert!(error.to_string().contains(path), "{error}");
    }
}
