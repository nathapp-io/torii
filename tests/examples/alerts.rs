//! The example commands for `[alerts]`, with stand-ins for what they call.

use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

use super::script;

const ALERT: &str = r#"{"event":"test","text":"Key \"a\" & $(b) `c` 80%","time":"x"}"#;
const TEXT: &str = "Key \"a\" & $(b) `c` 80%";

/// Keeps its arguments, a line each, and its stdin.
const STAND_IN: &str = "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > \"$SEEN/args\"\n\
                        [ -t 0 ] || cat > \"$SEEN/in\"\n";

fn run(example: &str, args: &[&str], called: &str) -> (Output, TempDir) {
    let dir = TempDir::new().unwrap();
    script(&dir.path().join(called), STAND_IN);
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let file = format!("{}/deploy/alerts/{example}", env!("CARGO_MANIFEST_DIR"));
    let mut child = Command::new(file)
        .args(args)
        .env("PATH", path)
        .env("SEEN", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(ALERT.as_bytes()).unwrap();
    drop(stdin);
    (child.wait_with_output().unwrap(), dir)
}

fn seen(dir: &TempDir, name: &str) -> String {
    fs::read_to_string(dir.path().join(name)).unwrap()
}

#[test]
fn the_telegram_example_keeps_the_token_off_the_command_line() {
    let files = TempDir::new().unwrap();
    let token = files.path().join("token");
    fs::write(&token, "123:zz-token\n").unwrap();

    let (ran, dir) = run("telegram.sh", &[token.to_str().unwrap(), "-42"], "curl");

    assert!(ran.status.success(), "{ran:?}");
    let args = seen(&dir, "args");
    assert!(!args.contains("zz-token"), "{args}");
    assert!(args.lines().any(|line| line == "chat_id=-42"), "{args}");
    assert!(
        args.lines().any(|line| line == format!("text={TEXT}")),
        "{args}"
    );
    let url = "url = \"https://api.telegram.org/bot123:zz-token/sendMessage\"\n";
    assert_eq!(seen(&dir, "in"), url);
}

/// It needs `plutil`, which only macOS has.
#[cfg(target_os = "macos")]
#[test]
fn the_macos_example_passes_the_text_as_an_argument() {
    let (ran, dir) = run("macos.sh", &[], "osascript");

    assert!(ran.status.success(), "{ran:?}");
    let args = seen(&dir, "args");
    assert_eq!(args.lines().last(), Some(TEXT), "{args}");
    assert_eq!(args.matches("80%").count(), 1, "{args}");
}
