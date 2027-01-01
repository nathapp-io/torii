//! A new file that is whole or not there: it is written under a name of its
//! own and then linked into place, which overwrites nothing. A process killed
//! on the way leaves only the file of that other name, which is in nobody's way.

use std::ffi::OsString;
use std::fs::{File, OpenOptions, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::master::handover::{KEPT, NEXT};
use crate::paths::Home;
use crate::{reset, rotate};

/// For its owner only.
const MODE: u32 = 0o600;

/// Where a file system cannot link a file to a second name.
const NO_HARD_LINKS: [i32; 6] = [
    libc::EPERM,
    libc::ENOTSUP,
    libc::EOPNOTSUPP,
    libc::ENOSYS,
    libc::EXDEV,
    libc::EMLINK,
];
/// Where it cannot sync a directory.
const NO_DIRECTORY_SYNC: [i32; 3] = [libc::EINVAL, libc::ENOTSUP, libc::EOPNOTSUPP];
/// What SQLite adds to the name of a database for its journal.
const JOURNAL: &str = "-journal";

/// A failure that came after the file had its final name.
#[derive(Debug, thiserror::Error)]
#[error("the file is at {} all the same, {left}: {cause}", path.display())]
struct Placed {
    path: PathBuf,
    left: &'static str,
    cause: std::io::Error,
}

fn placed_at(path: &Path, left: &'static str, cause: std::io::Error) -> std::io::Error {
    let path = path.to_path_buf();
    std::io::Error::new(cause.kind(), Placed { path, left, cause })
}

/// What `left` says of a file that is there but is not whole.
const INCOMPLETE: &str = "not complete, as it could not be removed";

/// The file that `error` says is there although it failed, and whether it is
/// whole; `None` when there is none.
pub(crate) fn placed(error: &std::io::Error) -> Option<bool> {
    let placed = error.get_ref()?.downcast_ref::<Placed>()?;
    Some(placed.left != INCOMPLETE)
}

/// Makes the file at `path`, which must not exist yet, with what `fill` puts
/// into it: `fill` is given the other name and the file open there. The file and
/// its name are on disk when this returns. Where the file system cannot link,
/// the file is written in place, and removed again if that fails.
pub(crate) fn new_file<E: From<std::io::Error>>(
    path: &Path,
    fill: impl FnOnce(&Path, &mut File) -> Result<(), E>,
) -> Result<(), E> {
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::from(ErrorKind::InvalidInput))?;
    let mut other = OsString::from(".");
    other.push(name);
    other.push(format!(".tmp-{:032x}", rand::random::<u128>()));
    let other = path.with_file_name(other);
    let mut file = create(&other)?;
    let made = (|| -> Result<(), E> {
        restrict(&other, &file)?;
        fill(&other, &mut file)?;
        file.sync_all()?;
        Ok(put(&other, path)?)
    })();
    if let Err(error) = std::fs::remove_file(&other) {
        tracing::warn!(%error, "cannot remove a temporary file");
    }
    made?;
    Ok(sync_directory(path)?)
}

/// A new file for its owner, to be restricted to just that; one that is there
/// is an error.
fn create(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(MODE)
        .open(path)
}

/// The umask may have narrowed the mode given at creation.
fn restrict(path: &Path, file: &File) -> std::io::Result<()> {
    step(path, Step::Restrict)?;
    file.set_permissions(Permissions::from_mode(MODE))
}

/// Gives the file at `from` the name `to`, which nothing may have yet.
fn put(from: &Path, to: &Path) -> std::io::Result<()> {
    let linked = step(to, Step::Link).and_then(|()| std::fs::hard_link(from, to));
    match linked {
        Err(error) if is_one_of(&error, &NO_HARD_LINKS) => write_in_place(from, to),
        done => done,
    }
}

fn write_in_place(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut source = File::open(from)?;
    let mut file = create(to)?;
    let written = restrict(to, &file)
        .and_then(|()| step(to, Step::Write))
        .and_then(|()| std::io::copy(&mut source, &mut file))
        .and_then(|_| file.sync_all());
    written.map_err(
        |cause| match step(to, Step::Remove).and_then(|()| std::fs::remove_file(to)) {
            Ok(()) => cause,
            Err(_) => placed_at(to, INCOMPLETE, cause),
        },
    )
}

/// So that the name of the file at `path` is on disk too.
pub(crate) fn sync_directory(path: &Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let synced = step(path, Step::SyncDirectory)
        .and_then(|()| File::open(parent.unwrap_or(Path::new("."))))
        .and_then(|directory| directory.sync_all());
    match synced {
        Err(error) if is_one_of(&error, &NO_DIRECTORY_SYNC) => Ok(()),
        synced => synced.map_err(|cause| placed_at(path, "but its name may not be on disk", cause)),
    }
}

fn is_one_of(error: &std::io::Error, numbers: &[i32]) -> bool {
    error
        .raw_os_error()
        .is_some_and(|number| numbers.contains(&number))
}

/// Removes what a process that was killed while it made a key or a copy has
/// left in the home. Only to be called while the admin socket's lock is held,
/// under which such files are written.
pub(crate) fn remove_leftovers(home: &Home) {
    let Ok(entries) = std::fs::read_dir(&home.dir) else {
        return;
    };
    let key = home.master_key();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let left = name.to_str().is_some_and(|name| is_leftover(name, &key));
        // A link or a directory of such a name is not one of ours.
        if left
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && let Err(error) = std::fs::remove_file(entry.path())
        {
            tracing::warn!(%error, "cannot remove a leftover temporary file");
        }
    }
}

/// Whether `name` is one `new_file` writes a key or a copy under, or that of
/// SQLite's journal beside such a copy.
fn is_leftover(name: &str, key: &Path) -> bool {
    let (name, journal) = match name.strip_suffix(JOURNAL) {
        Some(name) => (name, true),
        None => (name, false),
    };
    let parts = name
        .strip_prefix('.')
        .and_then(|name| name.rsplit_once(".tmp-"));
    let Some((made, random)) = parts else {
        return false;
    };
    let hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    if random.len() != 32 || !random.bytes().all(hex) {
        return false;
    }
    let dated = |prefix| {
        let seconds = made.strip_prefix(prefix);
        seconds.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    };
    let is_key = || made == NEXT || dated(KEPT) || key.file_name().is_some_and(|key| key == made);
    dated(reset::COPY_NAME) || dated(rotate::COPY_NAME) || (!journal && is_key())
}

/// The steps a test can have fail, as a file system does that cannot do them.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Step {
    Link,
    /// Setting the permissions of a file just created.
    Restrict,
    /// Writing a file in place, where it could not be linked.
    Write,
    /// Removing that file again.
    Remove,
    SyncDirectory,
}

/// Fails here if a test has asked for it for `path`.
fn step(path: &Path, step: Step) -> std::io::Result<()> {
    #[cfg(test)]
    faults::at(path, step)?;
    #[cfg(not(test))]
    let _ = (path, step);
    Ok(())
}

#[cfg(test)]
pub(crate) mod faults;
#[cfg(test)]
mod tests;
