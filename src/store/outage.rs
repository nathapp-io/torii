//! A database that cannot be used for now: which errors say so, what callers
//! and the operator are told, and how often the log says why.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{Cause, StoreError, postgres, sqlite};

/// What a caller or the operator is told. The cause goes to the log only.
pub(crate) const UNAVAILABLE_MESSAGE: &str = "the gateway's database cannot be reached";

/// The least time between two lines of one kind.
const LOG_EVERY: Duration = Duration::from_secs(1);

/// Why the database cannot be used for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    Unreachable(Cause),
    Busy,
    CannotOpen,
    DiskFull,
    ReadOnly,
    Io,
    /// The server is out of memory or another resource.
    Resources,
}

impl Trouble {
    /// Whether it will not pass until someone does something about it.
    fn needs_operator(self) -> bool {
        match self {
            Trouble::Unreachable(cause) => {
                matches!(cause, Cause::NoWrites | Cause::SignInRefused | Cause::Tls)
            }
            Trouble::Busy => false,
            _ => true,
        }
    }
}

impl StoreError {
    /// Whether the database cannot be reached or used for now, so that nothing
    /// can be said of a key, an account or a limit.
    pub fn is_unavailable(&self) -> bool {
        self.trouble().is_some()
    }

    fn trouble(&self) -> Option<Trouble> {
        match self {
            StoreError::Unavailable(cause) => Some(Trouble::Unreachable(*cause)),
            StoreError::Sqlite(error) => sqlite::trouble(error),
            StoreError::Postgres(error) => postgres::trouble(error),
            _ => None,
        }
    }
}

/// Which line is paced.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    Use,
    Record,
    /// A conversation's binding, which the request goes on without.
    Bind,
}

/// Each line is paced apart for each kind of trouble, so that a full disk is
/// not hidden by calls that time out.
type Kind = (Line, Option<Trouble>);

/// When a kind of line was last written, and how many were held back since.
#[derive(Default)]
struct Pace {
    last: Option<Instant>,
    held_back: u64,
}

/// Whether a line of this kind may be written at `now`: if so, how many were
/// held back before it.
fn turn(paces: &mut Vec<(Kind, Pace)>, kind: Kind, now: Instant) -> Option<u64> {
    let index = paces.iter().position(|(of, _)| *of == kind);
    let index = index.unwrap_or_else(|| {
        paces.push((kind, Pace::default()));
        paces.len() - 1
    });
    let pace = &mut paces[index].1;
    let due = pace
        .last
        .is_none_or(|last| now.duration_since(last) >= LOG_EVERY);
    if !due {
        pace.held_back += 1;
        return None;
    }
    pace.last = Some(now);
    Some(std::mem::take(&mut pace.held_back))
}

/// `turn` for the whole process. The lock is not held while the line is written.
fn turn_now(kind: Kind) -> Option<u64> {
    static PACES: Mutex<Vec<(Kind, Pace)>> = Mutex::new(Vec::new());
    let mut paces = PACES.lock().unwrap_or_else(PoisonError::into_inner);
    turn(&mut paces, kind, Instant::now())
}

/// Says why a call was refused, at most once a second for each cause, so that
/// an outage does not fill the log. Each refused request still has its own
/// line.
pub(crate) fn log_unavailable(error: &StoreError) {
    let trouble = error.trouble();
    let Some(held_back) = turn_now((Line::Use, trouble)) else {
        return;
    };
    if trouble.is_some_and(Trouble::needs_operator) {
        tracing::error!(%error, held_back, "the store cannot be used");
    } else {
        tracing::warn!(%error, held_back, "the store cannot be used");
    }
}

/// `log_unavailable` for an account's state that could not be stored.
pub(crate) fn log_unrecorded(provider: &str, error: &StoreError) {
    let trouble = error.trouble();
    let Some(held_back) = turn_now((Line::Record, trouble)) else {
        return;
    };
    if trouble.is_none_or(Trouble::needs_operator) {
        tracing::error!(provider, %error, held_back, "cannot record the account's state");
    } else {
        tracing::warn!(provider, %error, held_back, "cannot record the account's state");
    }
}

/// `log_unrecorded` for a conversation's binding that could not be read or
/// written: the request goes on, and that conversation is not remembered.
pub(crate) fn log_unbound(provider: &str, error: &StoreError) {
    let trouble = error.trouble();
    let Some(held_back) = turn_now((Line::Bind, trouble)) else {
        return;
    };
    if trouble.is_none_or(Trouble::needs_operator) {
        tracing::error!(provider, %error, held_back, "cannot keep the conversation's account");
    } else {
        tracing::warn!(provider, %error, held_back, "cannot keep the conversation's account");
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::ffi;

    use super::*;
    use crate::store::{Cause, Store};

    fn code(code: i32) -> StoreError {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
    }

    #[test]
    fn only_a_database_that_cannot_be_used_for_now_is_unavailable() {
        let unavailable = [
            code(ffi::SQLITE_BUSY),
            code(ffi::SQLITE_BUSY_SNAPSHOT),
            code(ffi::SQLITE_LOCKED),
            code(ffi::SQLITE_CANTOPEN),
            code(ffi::SQLITE_FULL),
            code(ffi::SQLITE_IOERR),
            code(ffi::SQLITE_READONLY),
            StoreError::Unavailable(Cause::ConnectionRefused),
        ];
        let failed = [
            code(ffi::SQLITE_ERROR),
            code(ffi::SQLITE_CORRUPT),
            code(ffi::SQLITE_CONSTRAINT),
            StoreError::Poisoned,
            StoreError::Cancelled,
            StoreError::Panicked,
            StoreError::LimitList,
        ];
        for error in unavailable {
            assert!(error.is_unavailable(), "{error:?}");
        }
        for error in failed {
            assert!(!error.is_unavailable(), "{error:?}");
        }
    }

    #[tokio::test]
    async fn a_full_database_is_unavailable() {
        let store = Store::open_in_memory().await.unwrap();
        // It may not grow past what it holds now.
        store
            .conn()
            .unwrap()
            .pragma_update(None, "max_page_count", 1)
            .unwrap();

        let error = store.add_account("prov", "one", &[0; 100_000]).await;

        let error = error.err().unwrap();
        assert!(error.to_string().contains("full"), "{error}");
        assert!(error.is_unavailable(), "{error:?}");
    }

    #[test]
    fn each_kind_of_line_is_written_once_a_second_and_counts_those_held_back() {
        let start = Instant::now();
        let mut paces = Vec::new();
        let timed_out = (Line::Use, Some(Trouble::Unreachable(Cause::TimedOut)));
        let full = (Line::Use, Some(Trouble::DiskFull));
        let mut at = |kind, ms| turn(&mut paces, kind, start + Duration::from_millis(ms));

        let written = [0, 1, 999, 1000, 1500, 2000].map(|ms| at(timed_out, ms));
        let other = at(full, 2000);

        assert_eq!(written, [Some(0), None, None, Some(2), None, Some(1)]);
        assert_eq!(other, Some(0));
    }

    #[test]
    fn what_the_operator_must_act_on_is_told_apart() {
        let failed = [ffi::SQLITE_FULL, ffi::SQLITE_READONLY, ffi::SQLITE_IOERR].map(code);
        let refused = [Cause::NoWrites, Cause::SignInRefused, Cause::Tls];
        for error in failed
            .into_iter()
            .chain(refused.map(StoreError::Unavailable))
        {
            let trouble = error.trouble().unwrap();
            assert!(trouble.needs_operator(), "{trouble:?}");
        }
        for error in [
            code(ffi::SQLITE_BUSY),
            StoreError::Unavailable(Cause::TimedOut),
        ] {
            let trouble = error.trouble().unwrap();
            assert!(!trouble.needs_operator(), "{trouble:?}");
        }
    }
}
