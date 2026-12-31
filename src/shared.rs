//! Whether other users of the machine may change what a path leads to.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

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
