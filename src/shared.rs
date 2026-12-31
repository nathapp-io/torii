//! Whether other users of the machine may change what a path leads to.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

pub(crate) const OTHERS_WRITE: u32 = 0o022;
/// In such a folder only the owner of an entry may move it.
const STICKY: u32 = 0o1000;

/// Whether anybody but root and `user` may put something else in the place of
/// `path`, or of a folder above it. `path` is one without links, and need not
/// be there itself.
pub(crate) fn open_above(path: &Path, user: u32) -> std::io::Result<bool> {
    for above in path.ancestors().skip(1) {
        let above = fs::symlink_metadata(above)?;
        let open = above.mode() & OTHERS_WRITE != 0 && above.mode() & STICKY == 0;
        if open || ![0, user].contains(&above.uid()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// How many links may lead on from one another, as systems have it.
const MOST_LINKS: usize = 40;

/// Where `path`, an absolute one, leads to; `None` when anybody but root and
/// `user` may change that: a folder on the way, or a link and what holds it.
pub(crate) fn followed(path: &Path, user: u32) -> std::io::Result<Option<PathBuf>> {
    // What is still to be gone through, the next one last.
    let mut left: Vec<PathBuf> = Vec::new();
    let push = |left: &mut Vec<PathBuf>, path: &Path| {
        let parts = path.components().rev();
        left.extend(parts.map(|part| PathBuf::from(part.as_os_str())));
    };
    push(&mut left, path);
    let (mut at, mut links) = (PathBuf::from("/"), 0);
    while let Some(part) = left.pop() {
        match part.components().next() {
            Some(Component::RootDir) => at = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                at.pop();
            }
            Some(Component::Normal(_)) => {
                let next = at.join(&part);
                if open_above(&next, user)? {
                    return Ok(None);
                }
                let found = fs::symlink_metadata(&next)?;
                if !found.is_symlink() {
                    at = next;
                    continue;
                }
                // In a folder for all, somebody else's link leads where they want.
                if ![0, user].contains(&found.uid()) {
                    return Ok(None);
                }
                links += 1;
                if links > MOST_LINKS {
                    return Err(ErrorKind::InvalidInput.into());
                }
                push(&mut left, &fs::read_link(&next)?);
            }
            _ => {}
        }
    }
    Ok(Some(at))
}
