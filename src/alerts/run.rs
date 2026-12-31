//! Running the operator's command: without a shell, with the alert on stdin,
//! and for a short time only.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::shared::{OTHERS_WRITE, open_above};

/// Where programs are looked for when torii was not told.
const DEFAULT_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const EXECUTE: u32 = 0o111;

/// Why an alert was not told. None names the command, as its words may hold
/// something private.
#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("the command of `alerts` cannot be looked at: {0}")]
    Missing(std::io::ErrorKind),
    #[error("the command of `alerts` is not a program that can be run")]
    NoProgram,
    #[error(
        "the command of `alerts` was not run: other users of this machine may change it, or a \
         folder that it is in"
    )]
    Open,
    #[error("the command of `alerts` could not be started: {0}")]
    Start(std::io::ErrorKind),
    #[error("the command of `alerts` was ended, as it took longer than {} seconds", .0.as_secs())]
    Slow(Duration),
    #[error("the command of `alerts` failed{}", .0.map_or(String::new(), |code| format!(" with exit code {code}")))]
    Failed(Option<i32>),
}

/// Runs `command` with `input` on its stdin, and waits for its end. When it
/// takes longer than `within`, or this is dropped, it is ended with all that
/// it started. What it prints is not kept: it may be a secret of its own.
pub async fn run(command: &[String], input: &[u8], within: Duration) -> Result<(), Fault> {
    let (program, arguments) = command.split_first().ok_or(Fault::NoProgram)?;
    check(Path::new(program))?;
    let from_torii = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut command = Command::new(program);
    command
        .args(arguments)
        // Among torii's own variables may be the address of the database.
        .env_clear()
        .env("PATH", from_torii("PATH").unwrap_or(DEFAULT_PATH.into()))
        .envs(from_torii("HOME").map(|home| (OsString::from("HOME"), home)))
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = command
        .spawn()
        .map_err(|error| Fault::Start(error.kind()))?;
    let mut group = Group(child.id());
    let stdin = child.stdin.take();
    let told = async {
        if let Some(mut stdin) = stdin {
            // It need not read it.
            let _ = stdin.write_all(input).await;
        }
    };
    let ended = async { tokio::join!(told, child.wait()).1 };
    let ended = tokio::time::timeout(within, ended).await;
    let status = ended
        .map_err(|_| Fault::Slow(within))?
        .map_err(|error| Fault::Start(error.kind()))?;
    // Its number may be another's from now on.
    group.0 = None;
    match status.success() {
        true => Ok(()),
        false => Err(Fault::Failed(status.code())),
    }
}

/// The processes of a command that has not ended.
struct Group(Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        let Some(id) = self.0.and_then(|id| i32::try_from(id).ok()) else {
            return;
        };
        // SAFETY: a signal to the group that the command was started in. Its
        // first process has not been waited for, so the number is still its own.
        unsafe { libc::kill(-id, libc::SIGKILL) };
    }
}

/// That nobody but root and the user torii runs as decides what is run.
fn check(program: &Path) -> Result<(), Fault> {
    let missing = |error: std::io::Error| Fault::Missing(error.kind());
    // SAFETY: it takes nothing and cannot fail.
    let user = unsafe { libc::geteuid() };
    let real = fs::canonicalize(program).map_err(missing)?;
    let file = fs::metadata(&real).map_err(missing)?;
    if !file.is_file() || file.mode() & EXECUTE == 0 {
        return Err(Fault::NoProgram);
    }
    let open = file.mode() & OTHERS_WRITE != 0 || ![0, user].contains(&file.uid());
    // Also what holds the link, if it is one.
    let above = |path: &Path| match path.parent().map(fs::canonicalize) {
        Some(Ok(folder)) => open_above(&folder.join("x"), user),
        Some(Err(error)) => Err(error),
        None => Ok(true),
    };
    if open || above(&real).map_err(missing)? || above(program).map_err(missing)? {
        return Err(Fault::Open);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
