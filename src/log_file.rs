//! A log file that is put aside when it is full. What cannot be written to it
//! goes to stderr: no trouble with the log keeps a request from its answer.

use std::ffi::OsString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Error, ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use tracing_subscriber::fmt::MakeWriter;

/// When a file is full, and how many full ones are kept: at most 60 MB in all.
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
pub const KEPT: usize = 5;

pub struct LogFile {
    path: PathBuf,
    max_bytes: u64,
    kept: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    file: Option<Open>,
    /// Whether stderr was told of the present trouble.
    told: bool,
    /// The same, of a full file that stays where it is.
    told_full: bool,
}

/// The file at the path, and what tells it from one that takes its place.
struct Open {
    file: File,
    size: u64,
    id: (u64, u64),
}

impl LogFile {
    /// `path` is written to from the first line on. When one more line would
    /// make it larger than `max_bytes` it becomes `<path>.1`, that one
    /// `<path>.2`, and so on up to `kept`.
    pub fn new(path: PathBuf, max_bytes: u64, kept: usize) -> LogFile {
        LogFile {
            path,
            max_bytes,
            kept,
            state: Mutex::default(),
        }
    }

    /// Writes one line with its end, to `stderr` if the file does not take it.
    /// Lines of several threads come one after the other.
    pub fn write_line(&self, line: &[u8], stderr: &mut dyn Write) {
        // Nothing that holds it can leave more than a size too small.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match self.append(&mut state, line) {
            Ok(None) => (state.told, state.told_full) = (false, false),
            Ok(Some(error)) => {
                state.told = false;
                if !std::mem::replace(&mut state.told_full, true) {
                    let _ = writeln!(
                        stderr,
                        "torii: cannot put the full log file aside: {error}; until it can, the \
                         file grows"
                    );
                }
            }
            Err(error) => {
                // Opened anew for the next line.
                state.file = None;
                // Nobody is left to tell when stderr fails too.
                if !std::mem::replace(&mut state.told, true) {
                    let _ = writeln!(
                        stderr,
                        "torii: cannot write the log file: {error}; until it can, the log \
                         goes here"
                    );
                }
                let _ = stderr.write_all(line);
            }
        }
    }

    /// Returns why a full file could not be put aside, if so. The line is in it
    /// then: a file that grows too large is better than none.
    fn append(&self, state: &mut State, line: &[u8]) -> std::io::Result<Option<Error>> {
        let found = std::fs::metadata(&self.path).ok();
        // Looked at each time, as others may empty the file or move it away.
        let mut open = match (state.file.take(), found) {
            (Some(open), Some(found)) if id(&found) == open.id => Open {
                size: found.len(),
                ..open
            },
            _ => open(&self.path)?,
        };
        let mut trouble = None;
        if open.size > 0 && open.size + line.len() as u64 > self.max_bytes {
            match self.put_aside() {
                Ok(()) => open = self::open(&self.path)?,
                Err(error) => trouble = Some(error),
            }
        }
        // One call, so that a line of another process does not come between.
        state.file.insert(open).file.write_all(line)?;
        Ok(trouble)
    }

    /// Moves each file one on; the last one is replaced.
    fn put_aside(&self) -> std::io::Result<()> {
        for number in (1..self.kept).rev() {
            match std::fs::rename(self.numbered(number), self.numbered(number + 1)) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        std::fs::rename(&self.path, self.numbered(1))
    }

    fn numbered(&self, number: usize) -> PathBuf {
        let mut name = OsString::from(&self.path);
        name.push(format!(".{number}"));
        name.into()
    }
}

/// Opens the file to add to it, made for its owner only if there is none.
fn open(path: &Path) -> std::io::Result<Open> {
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        // So that a pipe without a reader fails instead of waiting for one.
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let found = file.metadata()?;
    if !found.is_file() {
        return Err(std::io::Error::other("it is not a regular file"));
    }
    Ok(Open {
        size: found.len(),
        id: id(&found),
        file,
    })
}

fn id(found: &Metadata) -> (u64, u64) {
    (found.dev(), found.ino())
}

/// What the log's lines are written through, each in one call.
pub struct Line<'a>(&'a LogFile);

impl Write for Line<'_> {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        self.0.write_line(line, &mut std::io::stderr());
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogFile {
    type Writer = Line<'a>;

    fn make_writer(&'a self) -> Line<'a> {
        Line(self)
    }
}

#[cfg(test)]
mod tests;
