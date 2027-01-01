//! No core dumps: one would put every secret in torii's memory on the disk.

use std::io;

/// Lets this process, and those it starts, write none. It cannot be undone.
pub fn forbid() -> io::Result<()> {
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: it reads a whole `rlimit` of this frame.
    match unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
