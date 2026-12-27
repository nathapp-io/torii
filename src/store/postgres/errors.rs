//! What an error of sqlx means here, and what may be said of it.

use std::sync::Arc;

use crate::store::outage::Trouble;
use crate::store::{Cause, StoreError};

const UNIQUE_VIOLATION: &str = "23505";

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> StoreError {
        Arc::new(error).into()
    }
}

impl From<Arc<sqlx::Error>> for StoreError {
    fn from(error: Arc<sqlx::Error>) -> StoreError {
        match unreachable(&error) {
            Some(cause) => StoreError::Unavailable(cause),
            None => StoreError::Postgres(error),
        }
    }
}

/// What a new connection is refused with when its server takes no writes.
#[derive(Debug, thiserror::Error)]
#[error("the server does not accept writes")]
pub(super) struct NoWrites;

/// Why the server could not be reached, if that is what `error` says.
fn unreachable(error: &sqlx::Error) -> Option<Cause> {
    use sqlx::Error as Sql;
    Some(match error {
        Sql::Io(error) => io_cause(error),
        Sql::Tls(_) => Cause::Tls,
        Sql::PoolTimedOut => Cause::NoConnection,
        Sql::PoolClosed | Sql::WorkerCrashed => Cause::Other,
        Sql::Configuration(refused) if refused.is::<NoWrites>() => Cause::NoWrites,
        _ => match server_code(error)?.as_str() {
            // A statement or an idle transaction it gave up on.
            "57014" | "25P03" => Cause::TimedOut,
            "53300" => Cause::NoConnection,
            // A server going down or starting.
            "57P01" | "57P02" | "57P03" => Cause::ShuttingDown,
            code if code.starts_with("08") => Cause::Other,
            code if code.starts_with("28") => Cause::SignInRefused,
            _ => return None,
        },
    })
}

/// The text of `error` is only looked at: it is never repeated.
fn io_cause(error: &std::io::Error) -> Cause {
    use std::io::ErrorKind;
    let text = error.to_string();
    let lookup = text.starts_with("failed to lookup address information")
        || text.contains("did not resolve");
    match error.kind() {
        _ if lookup => Cause::NameLookup,
        // Not found: no socket at that path.
        ErrorKind::ConnectionRefused | ErrorKind::NotFound => Cause::ConnectionRefused,
        ErrorKind::TimedOut => Cause::TimedOut,
        // How a failed handshake, such as a certificate not accepted, arrives.
        ErrorKind::InvalidData => Cause::Tls,
        _ => Cause::Other,
    }
}

fn server_code(error: &sqlx::Error) -> Option<String> {
    let code = error.as_database_error()?.code()?;
    Some(code.into_owned())
}

/// Why a server that answered cannot be used for now, if `error` says so. The
/// error stays what it is, so that its code is logged.
pub(in crate::store) fn trouble(error: &sqlx::Error) -> Option<Trouble> {
    Some(match server_code(error)?.as_str() {
        "53100" => Trouble::DiskFull,
        "58030" => Trouble::Io,
        // A write refused, as by a server that has become a standby.
        "25006" => Trouble::ReadOnly,
        code if code.starts_with("53") => Trouble::Resources,
        _ => return None,
    })
}

/// Whether the server gave up on the statement, as at its time limit.
pub(super) fn cancelled(error: &sqlx::Error) -> bool {
    server_code(error).as_deref() == Some("57014")
}

/// Whether the server says that it is no longer the one to use: it takes no
/// writes, or it is shutting down or starting.
pub(super) fn server_left(error: &sqlx::Error) -> bool {
    let code = server_code(error);
    matches!(code.as_deref(), Some("25006" | "57P01" | "57P02" | "57P03"))
}

/// Whether `error` is about the values that were sent: a data error, a broken
/// constraint, or a value that could not be sent at all.
pub(in crate::store) fn is_about_the_row(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Encode(_))
        || server_code(error).is_some_and(|code| code.starts_with("22") || code.starts_with("23"))
}

/// What is said of an error: words of our own and the server's code. Nothing
/// the server or sqlx says is repeated, as it can name a user, a database, a
/// table or a host.
pub(in crate::store) fn shown(error: &sqlx::Error) -> String {
    use sqlx::Error as Sql;
    let Some(code) = server_code(error) else {
        let words = match error {
            Sql::Configuration(_) => "the connection settings were refused",
            Sql::Encode(_) => "a value could not be sent",
            Sql::Decode(_) | Sql::ColumnDecode { .. } => "a value could not be read",
            Sql::Protocol(_) => "the server's reply was not understood",
            _ => "the call failed",
        };
        return words.to_string();
    };
    let words = match code.get(..2) {
        Some("22") => "a value was refused",
        Some("23") => "a constraint was broken",
        Some("3D" | "3F") => "there is no such database or schema",
        Some("40") => "the transaction was rolled back",
        Some("42") => "the statement was refused; check the schema and the permissions",
        Some("53") => "the server is out of a resource",
        Some("55") => "the server is not ready for the statement",
        _ => "the server refused the call",
    };
    format!("{words} (SQLSTATE {code})")
}

/// `duplicate` for a UNIQUE violation, else the error itself.
pub(super) fn duplicate_or(error: sqlx::Error, duplicate: StoreError) -> StoreError {
    if server_code(&error).is_some_and(|code| code == UNIQUE_VIOLATION) {
        duplicate
    } else {
        error.into()
    }
}
