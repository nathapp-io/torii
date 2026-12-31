//! The question that a terminal gets before a key or an account is lost.

use std::fs::File;
use std::io::Write;
use std::os::fd::{FromRawFd, OwnedFd};
use std::process::Stdio;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use super::common::{TestGateway, torii};
use super::support::*;

/// Both ends of a new terminal: the user's and the program's.
fn terminal() -> (File, OwnedFd) {
    let (mut user, mut program) = (-1, -1);
    // SAFETY: both numbers are valid to write to, and no name, settings or size
    // are asked for or given.
    let made =
        unsafe { libc::openpty(&mut user, &mut program, null_mut(), null_mut(), null_mut()) };
    assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: `openpty` succeeded, so both are open and nothing else owns them.
    unsafe { (File::from_raw_fd(user), OwnedFd::from_raw_fd(program)) }
}

/// Runs the binary with a terminal as stdin, at which `typed` is typed.
async fn at_terminal(gateway: &TestGateway, args: &[&str], typed: &str) -> Ran {
    let (mut user, program) = terminal();
    user.write_all(typed.as_bytes()).unwrap();
    let mut command = torii(gateway.home.path());
    command.args(args).stdin(Stdio::from(program));
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    // Off the runtime's thread, so that the gateway in this process can answer.
    let ended = tokio::task::spawn_blocking(move || {
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                child.kill().unwrap();
                panic!("it still waits for an answer");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.wait_with_output().unwrap()
    });
    let output = ended.await.unwrap();
    // Open until now: closing it would hang up the terminal.
    drop(user);
    Ran {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// End of input, as Ctrl-D at the start of a line types it.
const CTRL_D: &str = "\u{4}";

const DELETE_KEY: &str = "Delete key 1 \"voice\" in project \"default\" for good? [y/N] ";
const REPLACE_KEY: &str = "Replace key 1 \"voice\" in project \"default\"? \
                           The old key stops working at once. [y/N] ";
const DELETE_ACCOUNT: &str = "Delete account 1 \"one\" of provider \"prov\" for good? [y/N] ";

/// A gateway with the key 1, `voice`, and the account 1, `one`.
async fn gateway() -> (TestGateway, String) {
    let (_upstream, gateway) = setup().await;
    let key = gateway.key("voice").await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    (gateway, key)
}

async fn works(gateway: &TestGateway, key: &str) -> bool {
    gateway.store.find_key(key).await.unwrap().is_some()
}

async fn accounts(gateway: &TestGateway) -> usize {
    gateway.store.list_accounts(None).await.unwrap().len()
}

#[tokio::test]
async fn without_a_yes_nothing_is_lost() {
    let (gateway, key) = gateway().await;
    let commands = [
        (["key", "delete", "1"], DELETE_KEY),
        (["key", "replace", "1"], REPLACE_KEY),
        (["account", "delete", "1"], DELETE_ACCOUNT),
    ];
    for (args, question) in commands {
        for typed in ["n\n", "\n", CTRL_D] {
            let ran = at_terminal(&gateway, &args, typed).await;

            assert_eq!(ran.code, Some(1), "{args:?} {typed:?}: {}", ran.stderr);
            assert_eq!(ran.stdout, "", "{args:?} {typed:?}");
            assert!(ran.stderr.starts_with(question), "{}", ran.stderr);
            let said = ran.stderr.trim_end();
            assert!(said.ends_with("torii: nothing was changed"), "{said}");
        }
    }
    assert!(works(&gateway, &key).await);
    assert_eq!(accounts(&gateway).await, 1);
}

#[tokio::test]
async fn a_yes_deletes_the_key() {
    let (gateway, key) = gateway().await;

    let ran = at_terminal(&gateway, &["key", "delete", "1"], "y\n").await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.starts_with(DELETE_KEY), "{}", ran.stderr);
    assert!(!works(&gateway, &key).await);
}

#[tokio::test]
async fn a_yes_deletes_the_account() {
    let (gateway, _) = gateway().await;

    let ran = at_terminal(&gateway, &["account", "delete", "1"], "yes\n").await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.starts_with(DELETE_ACCOUNT), "{}", ran.stderr);
    assert_eq!(accounts(&gateway).await, 0);
}

#[tokio::test]
async fn a_replaced_key_is_all_that_goes_to_stdout() {
    let (gateway, old) = gateway().await;

    let ran = at_terminal(&gateway, &["key", "replace", "1"], "y\n").await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.starts_with(REPLACE_KEY), "{}", ran.stderr);
    assert!(works(&gateway, ran.stdout.trim_end()).await);
    assert_eq!(ran.stdout.lines().count(), 1, "{}", ran.stderr);
    assert!(!works(&gateway, &old).await);
}

#[tokio::test]
async fn with_yes_given_nothing_is_asked() {
    let (gateway, _) = gateway().await;
    for args in [
        ["key", "replace", "1", "--yes"],
        ["key", "delete", "1", "--yes"],
        ["account", "delete", "1", "--yes"],
    ] {
        let ran = at_terminal(&gateway, &args, "").await;

        assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
        assert!(!ran.stderr.contains("[y/N]"), "{}", ran.stderr);
    }
}

#[tokio::test]
async fn an_id_that_is_not_there_is_not_asked_about() {
    let (gateway, _) = gateway().await;
    for (args, said) in [
        (["key", "delete", "99"], "no such key"),
        (["key", "replace", "99"], "no such key"),
        (["account", "delete", "99"], "no such account"),
    ] {
        let ran = at_terminal(&gateway, &args, "").await;

        assert_eq!(ran.code, Some(1), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.contains(said), "{}", ran.stderr);
        assert!(!ran.stderr.contains("[y/N]"), "{}", ran.stderr);
    }
}
