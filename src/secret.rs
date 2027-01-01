//! Sealing provider secrets at rest with a master key kept in its own file.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::publish;

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
/// The length of sealed data that holds nothing: anything shorter is damaged.
pub(crate) const SHORTEST_SEALED: usize = NONCE_LEN + TAG_LEN;
/// What a key file may not allow. A group may read it, as it does a secret
/// mounted into a container.
const REFUSED_ACCESS: u32 = 0o037;
/// More than a key in either form with any white space around it.
const LONGEST_FILE: u64 = 1024;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("cannot access master key file {}: {cause}", path.display())]
    Io {
        path: PathBuf,
        cause: std::io::Error,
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

/// The key that seals provider secrets. Deliberately not `Debug`. It is wiped
/// when dropped, and boxed so that a move leaves no copy behind.
pub struct MasterKey(Box<Zeroizing<[u8; KEY_LEN]>>);

impl MasterKey {
    /// `None` when `bytes` has another length than a key.
    fn copied_from(bytes: &[u8]) -> Option<MasterKey> {
        let mut key = MasterKey(Box::default());
        (bytes.len() == KEY_LEN).then(|| {
            key.0.copy_from_slice(bytes);
            key
        })
    }

    /// Reads the key at `path`, first creating it with a random key if absent.
    pub fn load_or_create(path: &Path) -> Result<MasterKey, SecretError> {
        // Looked for first: a key that is there may be in a place where
        // nothing can be written.
        if path.symlink_metadata().is_ok() {
            return MasterKey::load(path);
        }
        match MasterKey::create_new(path) {
            Err(SecretError::Io { cause, .. }) if cause.kind() == ErrorKind::AlreadyExists => {
                MasterKey::load(path)
            }
            made => made,
        }
    }

    /// Writes a random key to `path`, which must not exist yet.
    pub(crate) fn create_new(path: &Path) -> Result<MasterKey, SecretError> {
        let key = MasterKey::generate();
        key.write_to(path)?;
        Ok(key)
    }

    /// Writes the key to `path`, which must not exist yet.
    pub(crate) fn write_to(&self, path: &Path) -> Result<(), SecretError> {
        publish::new_file(path, |_, file| file.write_all(&self.0[..])).map_err(|source| {
            SecretError::Io {
                path: path.to_path_buf(),
                cause: source,
            }
        })
    }

    /// Reads the key at `path`: a file of exactly 32 bytes is a raw key, and
    /// any other holds it as base64.
    pub fn load(path: &Path) -> Result<MasterKey, SecretError> {
        // A key pasted where its path belongs must not be repeated.
        let io_error = |source| match is_key(path) {
            true => SecretError::KeyAsPath,
            false => SecretError::Io {
                path: path.to_path_buf(),
                cause: source,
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
        // Room for all of it from the start: growing would leave a copy behind.
        let mut bytes = Zeroizing::new(Vec::with_capacity(2 * LONGEST_FILE as usize));
        file.take(LONGEST_FILE)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        MasterKey::parse(&bytes, path)
    }

    /// Nothing of `bytes` is repeated in an error.
    fn parse(bytes: &[u8], path: &Path) -> Result<MasterKey, SecretError> {
        if let Some(key) = MasterKey::copied_from(bytes) {
            return Ok(key);
        }
        let path = path.to_path_buf();
        let text = bytes.trim_ascii();
        match STANDARD.decode(text).map(Zeroizing::new) {
            Ok(decoded) => MasterKey::copied_from(&decoded).ok_or(SecretError::Length { path }),
            // Text that was meant to be base64, rather than raw bytes.
            Err(_) if !text.is_empty() && text.iter().all(is_text) => {
                Err(SecretError::Format { path })
            }
            Err(_) => Err(SecretError::Length { path }),
        }
    }

    pub(crate) fn is(&self, other: &MasterKey) -> bool {
        self.0[..] == other.0[..]
    }

    pub fn generate() -> MasterKey {
        let mut key = MasterKey(Box::default());
        rand::fill(&mut key.0[..]);
        key
    }

    /// The key as text: standard base64 with padding.
    pub fn to_base64(&self) -> String {
        STANDARD.encode(&self.0[..])
    }

    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        self.seal_for(b"", plain)
    }

    /// Returns a random nonce followed by the ciphertext, which opens only with
    /// the same `owner`. An empty one is as none.
    pub(crate) fn seal_for(&self, owner: &[u8], plain: &[u8]) -> Vec<u8> {
        let nonce: [u8; NONCE_LEN] = rand::random();
        let payload = Payload {
            msg: plain,
            aad: owner,
        };
        match self.cipher().encrypt(&XNonce::from(nonce), payload) {
            Ok(ciphertext) => [nonce.as_slice(), &ciphertext].concat(),
            // Only reachable past the cipher's 256 GiB message limit. The empty
            // result is rejected by `open`.
            Err(_) => Vec::new(),
        }
    }

    /// What was sealed. It is wiped when dropped.
    pub fn open(&self, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        self.open_for(b"", sealed)
    }

    pub(crate) fn open_for(
        &self,
        owner: &[u8],
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        let (nonce, ciphertext) = sealed
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(SecretError::Unsealable)?;
        self.cipher()
            .decrypt(
                &XNonce::from(*nonce),
                Payload {
                    msg: ciphertext,
                    aad: owner,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| SecretError::Unsealable)
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new((&**self.0).into())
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
