//! Sealing provider secrets at rest with a master key kept in its own file.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use chacha20poly1305::aead::Aead;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
/// The length of sealed data that holds nothing: anything shorter is damaged.
pub(crate) const SHORTEST_SEALED: usize = NONCE_LEN + TAG_LEN;
const KEY_FILE_MODE: u32 = 0o600;
/// What a key file may not allow. A group may read it, as it does a secret
/// mounted into a container.
const REFUSED_ACCESS: u32 = 0o037;
/// More than a key in either form with any white space around it.
const LONGEST_FILE: u64 = 1024;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("cannot access master key file {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "master key file {} is open to others, or its group may change it; run chmod 600 on it",
        path.display()
    )]
    Permissions { path: PathBuf },
    #[error("master key file {} must hold 32 bytes, raw or as base64", path.display())]
    Length { path: PathBuf },
    #[error("master key file {} is neither 32 raw bytes nor base64", path.display())]
    Format { path: PathBuf },
    #[error("master key file {} is not a regular file", path.display())]
    NotAFile { path: PathBuf },
    #[error(
        "the master key file path given reads as a key, so it is not shown; give \
         TORII_MASTER_KEY_FILE the path of a file that holds the key"
    )]
    KeyAsPath,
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

    /// Reads the key at `path`: a file of exactly 32 bytes is a raw key, and
    /// any other holds it as base64.
    pub fn load(path: &Path) -> Result<MasterKey, SecretError> {
        // A key pasted where its path belongs must not be repeated.
        let io_error = |source| match is_key(path) {
            true => SecretError::KeyAsPath,
            false => SecretError::Io {
                path: path.to_path_buf(),
                source,
            },
        };
        // Not to wait for a writer, as opening a pipe would. What was opened
        // is what is checked, whatever the path names by then.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(io_error)?;
        let found = file.metadata().map_err(io_error)?;
        if !found.is_file() {
            return Err(SecretError::NotAFile {
                path: path.to_path_buf(),
            });
        }
        if found.permissions().mode() & REFUSED_ACCESS != 0 {
            return Err(SecretError::Permissions {
                path: path.to_path_buf(),
            });
        }
        let mut bytes = Vec::new();
        file.take(LONGEST_FILE)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        MasterKey::parse(&bytes, path)
    }

    /// Nothing of `bytes` is repeated in an error.
    fn parse(bytes: &[u8], path: &Path) -> Result<MasterKey, SecretError> {
        if let Ok(raw) = bytes.try_into() {
            return Ok(MasterKey(raw));
        }
        let path = path.to_path_buf();
        let text = bytes.trim_ascii();
        match STANDARD.decode(text) {
            Ok(decoded) => decoded
                .try_into()
                .map(MasterKey)
                .map_err(|_| SecretError::Length { path }),
            // Text that was meant to be base64, rather than raw bytes.
            Err(_) if !text.is_empty() && text.iter().all(is_text) => {
                Err(SecretError::Format { path })
            }
            Err(_) => Err(SecretError::Length { path }),
        }
    }

    pub fn generate() -> MasterKey {
        MasterKey(rand::random())
    }

    /// The key as text: standard base64 with padding.
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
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

fn is_text(byte: &u8) -> bool {
    byte.is_ascii_graphic() || byte.is_ascii_whitespace()
}

/// Whether the path itself reads as a key in base64, in either alphabet, with
/// or without its padding, quotes or white space around it.
fn is_key(path: &Path) -> bool {
    let mut text = path.as_os_str().as_encoded_bytes().trim_ascii();
    for quote in *b"\"'" {
        let inner = text.strip_prefix(&[quote]);
        if let Some(inner) = inner.and_then(|rest| rest.strip_suffix(&[quote])) {
            text = inner.trim_ascii();
        }
    }
    while let Some(unpadded) = text.strip_suffix(b"=") {
        text = unpadded;
    }
    [STANDARD_NO_PAD, URL_SAFE_NO_PAD]
        .iter()
        .any(|form| form.decode(text).is_ok_and(|key| key.len() == KEY_LEN))
}

#[cfg(test)]
mod tests;
