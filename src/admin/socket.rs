//! Taking the admin socket, without stealing it from a running gateway.

use std::fs::{File, OpenOptions, Permissions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use tokio::net::UnixListener;

const SOCKET_MODE: u32 = 0o600;
const LOCK_FILE: &str = "admin.lock";

#[derive(Debug, thiserror::Error)]
pub enum SocketError {
    #[error("a gateway is already running: it holds the admin socket {}", .0.display())]
    InUse(PathBuf),
    #[error("{} exists and is not a socket; move it away", .0.display())]
    NotASocket(PathBuf),
    #[error("cannot listen on the admin socket {}: {cause}", path.display())]
    Io {
        path: PathBuf,
        cause: std::io::Error,
    },
}

/// Holds the socket for one gateway. Dropping it removes the socket file and
/// then releases the lock.
pub struct SocketGuard {
    path: PathBuf,
    lock: File,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        // A file left behind is removed by the next start.
        if let Err(error) = std::fs::remove_file(&self.path) {
            tracing::warn!(%error, "cannot remove the admin socket");
        }
        // Closing it is not enough: a child process started by another thread
        // shares the lock until it runs its program.
        if let Err(error) = self.lock.unlock() {
            tracing::warn!(%error, "cannot release the admin socket's lock");
        }
    }
}

/// Listens on `path` with mode 0600, replacing a socket left by a dead process.
/// A lock beside it keeps two gateways starting at once from both taking it.
pub fn bind(path: &Path) -> Result<(UnixListener, SocketGuard), SocketError> {
    let failed = |source| SocketError::Io {
        path: path.to_path_buf(),
        cause: source,
    };
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(SOCKET_MODE)
        .open(path.with_file_name(LOCK_FILE))
        .map_err(failed)?;
    lock.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => SocketError::InUse(path.to_path_buf()),
        TryLockError::Error(source) => failed(source),
    })?;
    remove_stale(path)?;
    let listener = UnixListener::bind(path).map_err(failed)?;
    let guard = SocketGuard {
        path: path.to_path_buf(),
        lock,
    };
    std::fs::set_permissions(path, Permissions::from_mode(SOCKET_MODE)).map_err(failed)?;
    Ok((listener, guard))
}

fn remove_stale(path: &Path) -> Result<(), SocketError> {
    let failed = |source| SocketError::Io {
        path: path.to_path_buf(),
        cause: source,
    };
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(error)),
    };
    if !found.file_type().is_socket() {
        return Err(SocketError::NotASocket(path.to_path_buf()));
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(SocketError::InUse(path.to_path_buf())),
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            std::fs::remove_file(path).map_err(failed)
        }
        Err(error) => Err(failed(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_released_socket_can_be_taken_while_a_child_holds_the_lock_file() {
        let home = tempfile::TempDir::new().unwrap();
        let path = home.path().join("admin.sock");
        let (listener, guard) = bind(&path).unwrap();
        // What a child process holds from its start until it runs its program.
        let _held = guard.lock.try_clone().unwrap();

        drop((listener, guard));

        bind(&path).map(drop).unwrap();
    }
}
