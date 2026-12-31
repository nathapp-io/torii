//! Reading the config file.

use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::ConfigError;

/// 1 MB, far more than a config needs.
const MAX_FILE_BYTES: u64 = 1 << 20;

/// The text of a regular file, or of a link to one, of at most the size a
/// config may have.
pub(super) fn read(path: &Path) -> Result<String, ConfigError> {
    let failed = |cause| ConfigError::Read {
        path: path.to_path_buf(),
        cause,
    };
    // So that opening a pipe does not wait for its writer. It is then refused.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(failed)?;
    if !file.metadata().map_err(failed)?.is_file() {
        let path = path.to_path_buf();
        return Err(ConfigError::NotAFile { path });
    }
    // One byte past the limit at most, also of a file that grows.
    let mut bytes = Vec::new();
    let mut limited = file.take(MAX_FILE_BYTES + 1);
    limited.read_to_end(&mut bytes).map_err(failed)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        let path = path.to_path_buf();
        return Err(ConfigError::TooLarge { path });
    }
    String::from_utf8(bytes)
        .map_err(|_| failed(std::io::Error::other("the file is not valid UTF-8")))
}
