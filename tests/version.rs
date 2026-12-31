//! `torii --version`, which needs no gateway and no home directory.

use std::process::{Command, Output};

fn torii(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_torii"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn version_names_the_release_and_the_commit_of_the_build() {
    let output = torii(&["--version"]);

    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text, format!("torii {}\n", torii::VERSION));
    let (release, commit) = match torii::VERSION.split_once(" (") {
        Some((release, rest)) => (release, rest.strip_suffix(')')),
        // A build from an unpacked archive knows no commit.
        None => (torii::VERSION, Some("0")),
    };
    assert_eq!(release, env!("CARGO_PKG_VERSION"));
    let commit = commit.unwrap();
    let hash = commit.strip_suffix("-modified").unwrap_or(commit);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()), "{commit}");
}

#[test]
fn the_short_form_says_the_same() {
    assert_eq!(torii(&["-V"]).stdout, torii(&["--version"]).stdout);
}

/// After `account add` the arguments may hold a secret, so nothing is quoted.
#[test]
fn a_version_flag_on_a_command_that_takes_a_secret_is_refused_as_before() {
    let output = torii(&["account", "add", "--version"]);

    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("usage: torii account add"), "{error}");
}

/// Dependabot leaves both alone, so that they are only ever raised together.
#[test]
fn the_image_builds_with_the_pinned_toolchain() {
    let read = |name: &str| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
        std::fs::read_to_string(path).unwrap()
    };
    let toolchain: toml::Table = read("rust-toolchain.toml").parse().unwrap();
    let channel = toolchain["toolchain"]["channel"].as_str().unwrap();

    let dockerfile = read("Dockerfile");

    assert!(channel.split('.').count() == 3, "{channel} is no version");
    let from = format!("FROM rust:{channel}-");
    assert!(dockerfile.starts_with(&from), "{dockerfile}");
}
