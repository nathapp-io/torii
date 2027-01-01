//! Copying a database that a gateway may have open, without being one.

use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::BUSY_WAIT;
use super::reset::vacuum_into;
use crate::store::StoreError;
use crate::store::master::{NAME, decoded};

/// Copies the database at `from` into the empty file at `to`: all that was
/// stored when the copying began. Whoever has it open goes on reading and
/// writing. Its schema is left at its step, also when this build has more.
pub(crate) fn copy_database(from: &Path, to: &Path) -> Result<(), StoreError> {
    // Not read-only: SQLite makes the `-wal` and `-shm` files of a database
    // that nobody has open. Without `CREATE`, a missing one stays missing.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(from, flags)?;
    conn.busy_timeout(BUSY_WAIT)?;
    vacuum_into(&conn, to)
}

/// Whether the copy at `path` is whole and is one of torii's.
pub(crate) fn is_sound(path: &Path) -> Result<bool, StoreError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let found: String = conn.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    let step: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok(found == "ok" && step > 0)
}

/// The master key check value in the copy at `path`; `None` also for one from
/// before there were any.
pub(crate) fn check_value(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let sql = "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')";
    if !conn.query_row(sql, [], |row| row.get(0))? {
        return Ok(None);
    }
    let found = conn.query_row(super::check::SELECT, [NAME], |row| row.get(0));
    Ok(found.optional()?.map(decoded))
}
