//! Failures a test asks for, by the directory and name of the file being made,
//! so that tests running beside each other are not touched.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::Step;

/// The directory, the start of the file's name, the step and the error number.
static FAULTS: Mutex<Vec<(PathBuf, String, Step, i32)>> = Mutex::new(Vec::new());

/// From now on `step` fails with `errno` for the files of `directory` whose
/// name starts with `name`.
pub(crate) fn set(directory: &Path, name: &str, step: Step, errno: i32) {
    let fault = (directory.to_path_buf(), name.to_string(), step, errno);
    let mut faults = FAULTS.lock().unwrap_or_else(PoisonError::into_inner);
    faults.push(fault);
}

pub(super) fn at(path: &Path, step: Step) -> std::io::Result<()> {
    let name = path.file_name().and_then(|name| name.to_str());
    let faults = FAULTS.lock().unwrap_or_else(PoisonError::into_inner);
    let found = faults.iter().find(|(directory, start, wanted, _)| {
        path.parent() == Some(directory)
            && name.is_some_and(|name| name.starts_with(start))
            && *wanted == step
    });
    match found {
        Some((.., errno)) => Err(std::io::Error::from_raw_os_error(*errno)),
        None => Ok(()),
    }
}
