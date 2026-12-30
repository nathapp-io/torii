//! Names the build: the release, and the commit it was made from.

use std::path::Path;
use std::process::Command;

/// What a build is made of. Only a change to these makes it a modified one.
const SOURCES: [&str; 4] = ["src", "build.rs", "Cargo.toml", "Cargo.lock"];

fn main() {
    println!("cargo::rerun-if-env-changed=TORII_COMMIT");
    for source in SOURCES {
        println!("cargo::rerun-if-changed={source}");
    }
    let release = env!("CARGO_PKG_VERSION");
    let version = match given().or_else(checked_out) {
        Some(commit) => format!("{release} ({commit})"),
        None => release.to_string(),
    };
    println!("cargo::rustc-env=TORII_VERSION={version}");
}

/// The commit a build without a checkout is told, such as that of the image.
fn given() -> Option<String> {
    let commit = std::env::var("TORII_COMMIT").ok()?;
    if commit.is_empty() {
        return None;
    }
    let usable = commit
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !usable {
        println!("cargo::warning=TORII_COMMIT is not a commit hash and is ignored");
    }
    usable.then_some(commit)
}

/// The commit of this checkout. An unpacked archive has none, also when it lies
/// inside a repository of something else.
fn checked_out() -> Option<String> {
    if !Path::new(".git").exists() {
        return None;
    }
    let commit = described();
    if commit.is_none() {
        println!("cargo::warning=git cannot read this checkout, so the build names no commit");
        // Never there, which makes the next build ask again.
        println!("cargo::rerun-if-changed=.git/torii-no-commit");
    }
    commit
}

fn described() -> Option<String> {
    // Written on every commit and checkout. Where git keeps no such log, the
    // missing file makes every build ask again.
    let log = git(&["rev-parse", "--git-path", "logs/HEAD"])?;
    println!("cargo::rerun-if-changed={log}");
    let commit = git(&["rev-parse", "--short=9", "HEAD"])?;
    let changes = git(&[&["status", "--porcelain", "--"], &SOURCES[..]].concat())?;
    Some(match changes.is_empty() {
        true => commit,
        false => format!("{commit}-modified"),
    })
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_string())
}
