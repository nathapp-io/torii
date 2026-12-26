//! Sealing provider secrets at rest with a master key kept in its own file.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::Aead;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const KEY_FILE_MODE: u32 = 0o600;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("cannot access master key file {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "master key file {} is accessible by group or others; run chmod 600 on it",
        path.display()
    )]
    Permissions { path: PathBuf },
    #[error("master key file {} must hold exactly 32 bytes", path.display())]
    Length { path: PathBuf },
    #[error("cannot open sealed secret: wrong master key or damaged data")]
    Unsealable,
}

/// The key that seals provider secrets. Deliberately not `Debug`.
pub struct MasterKey([u8; KEY_LEN]);

impl MasterKey {
    /// Reads the key at `path`, first creating it with a random key if absent.
    pub fn load_or_create(path: &Path) -> Result<MasterKey, SecretError> {
        let io_error = |source| SecretError::Io {
            path: path.to_path_buf(),
            source,
        };
        let created = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(KEY_FILE_MODE)
            .open(path);
        match created {
            Ok(file) => MasterKey::create(file).map_err(io_error),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => MasterKey::load(path),
            Err(error) => Err(io_error(error)),
        }
    }

    fn create(mut file: File) -> std::io::Result<MasterKey> {
        let key: [u8; KEY_LEN] = rand::random();
        // The umask may have narrowed the mode given at creation.
        file.set_permissions(std::fs::Permissions::from_mode(KEY_FILE_MODE))?;
        file.write_all(&key)?;
        file.sync_all()?;
        Ok(MasterKey(key))
    }

    fn load(path: &Path) -> Result<MasterKey, SecretError> {
        let io_error = |source| SecretError::Io {
            path: path.to_path_buf(),
            source,
        };
        let file = File::open(path).map_err(io_error)?;
        let mode = file.metadata().map_err(io_error)?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(SecretError::Permissions {
                path: path.to_path_buf(),
            });
        }
        let mut bytes = Vec::with_capacity(KEY_LEN + 1);
        file.take(KEY_LEN as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        let key = bytes.try_into().map_err(|_| SecretError::Length {
            path: path.to_path_buf(),
        })?;
        Ok(MasterKey(key))
    }

    /// Returns a random nonce followed by the ciphertext.
    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        let nonce: [u8; NONCE_LEN] = rand::random();
        match self.cipher().encrypt(&XNonce::from(nonce), plain) {
            Ok(ciphertext) => [nonce.as_slice(), &ciphertext].concat(),
            // Only reachable past the cipher's 256 GiB message limit. The empty
            // result is rejected by `open`.
            Err(_) => Vec::new(),
        }
    }

    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, SecretError> {
        let (nonce, ciphertext) = sealed
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(SecretError::Unsealable)?;
        self.cipher()
            .decrypt(&XNonce::from(*nonce), ciphertext)
            .map_err(|_| SecretError::Unsealable)
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&self.0.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn key_in(dir: &TempDir) -> MasterKey {
        MasterKey::load_or_create(&dir.path().join("m.key")).unwrap()
    }

    #[test]
    fn seal_round_trips_and_differs_each_time() {
        let tmp = TempDir::new().unwrap();
        let k = key_in(&tmp);

        let a = k.seal(b"sk-real");
        let b = k.seal(b"sk-real");

        assert_ne!(a, b);
        assert_eq!(k.open(&a).unwrap(), b"sk-real");
        assert_eq!(k.open(&b).unwrap(), b"sk-real");
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let k = key_in(&tmp);
        let sealed = k.seal(b"sk-real");

        for index in [0, sealed.len() - 1] {
            let mut tampered = sealed.clone();
            tampered[index] ^= 1;
            assert!(matches!(k.open(&tampered), Err(SecretError::Unsealable)));
        }
        assert!(matches!(k.open(b"short"), Err(SecretError::Unsealable)));
    }

    #[test]
    fn key_file_is_0600_and_reused() {
        let tmp = TempDir::new().unwrap();
        let sealed = key_in(&tmp).seal(b"sk-real");

        let mode = std::fs::metadata(tmp.path().join("m.key"))
            .unwrap()
            .permissions()
            .mode();

        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(key_in(&tmp).open(&sealed).unwrap(), b"sk-real");
    }

    #[test]
    fn refuses_group_readable_key_file() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("m.key");
        key_in(&tmp);

        for mode in [0o644, 0o640, 0o604] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            let result = MasterKey::load_or_create(&path);
            assert!(matches!(result, Err(SecretError::Permissions { .. })));
        }
    }

    #[test]
    fn refuses_key_file_of_the_wrong_length() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("m.key");
        key_in(&tmp);

        for length in [31, 33] {
            std::fs::write(&path, vec![7u8; length]).unwrap();
            let result = MasterKey::load_or_create(&path);
            assert!(matches!(result, Err(SecretError::Length { .. })));
        }
    }
}
