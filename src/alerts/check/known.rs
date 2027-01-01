//! What a check keeps for the next one, in a file, as each is a process of its
//! own.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// In seconds. What lasts is told again after that.
const AGAIN: u64 = 86_400;
/// More than the file ever holds.
const MOST_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Known {
    /// From the last config that could be read.
    pub target: Option<Target>,
    pub down: Trouble,
    pub backup: Trouble,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Target {
    pub command: Vec<String>,
    pub listen: SocketAddr,
}

/// One thing that is well or not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Trouble {
    /// In how many checks in a row it was there.
    checks: u32,
    /// When it was told last, in seconds since 1970.
    told: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum News {
    There,
    Over,
}

impl Trouble {
    /// How it stands after a check, and what is to be told then. It is told once
    /// it was there in `checks` of them in a row.
    pub fn step(self, there: bool, checks: u32, now: u64) -> (Trouble, Option<News>) {
        if !there {
            return (Trouble::default(), self.told.map(|_| News::Over));
        }
        let seen = self.checks.saturating_add(1);
        // `None` also when the clock was set back since.
        let lately = |told: u64| now.checked_sub(told).is_some_and(|ago| ago < AGAIN);
        let tell = seen >= checks && !self.told.is_some_and(lately);
        let after = Trouble {
            checks: seen,
            told: if tell { Some(now) } else { self.told },
        };
        (after, tell.then_some(News::There))
    }

    /// The same while its news have not been told.
    pub fn untold(self, before: Trouble) -> Trouble {
        Trouble {
            told: before.told,
            ..self
        }
    }
}

/// The file, which no other check has open meanwhile.
pub(super) struct Kept {
    file: File,
    /// As it is in the file; `None` when there is nothing of use in it.
    known: Option<Known>,
}

impl Kept {
    /// `WouldBlock` while another check has it.
    pub fn open(path: &Path) -> std::io::Result<Kept> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => ErrorKind::WouldBlock.into(),
            std::fs::TryLockError::Error(error) => error,
        })?;
        let mut bytes = Vec::new();
        (&mut file).take(MOST_BYTES).read_to_end(&mut bytes)?;
        let known = serde_json::from_slice(&bytes).ok();
        Ok(Kept { file, known })
    }

    pub fn known(&self) -> Known {
        self.known.clone().unwrap_or_default()
    }

    /// Written over the old content, so that it also works on a full disk.
    pub fn keep(&mut self, known: &Known) -> std::io::Result<()> {
        if self.known.as_ref() == Some(known) {
            return Ok(());
        }
        let bytes = serde_json::to_vec(known)?;
        // What is in the file when this fails is not known.
        self.known = None;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&bytes)?;
        self.file.set_len(bytes.len() as u64)?;
        self.known = Some(known.clone());
        Ok(())
    }
}

impl Drop for Kept {
    /// At once: a process that is just being started has the file open too, and
    /// would hold the lock on for a moment.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests;
