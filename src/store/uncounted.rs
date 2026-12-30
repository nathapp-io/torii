//! The setting that stops a key's requests when one of them is not counted.
//! It is the time from which such a request stops the key; no time allows them
//! all. Nothing of its own says that a key is stopped: it follows from the
//! ledger, the setting and the time, as a reached limit does.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::ledger::millis;
use super::{Backend, Store, StoreError};

impl Store {
    /// Sets the time from which a request of the key that is not counted stops
    /// it; `None` allows them all. Returns false when there is no such key, or
    /// it is deleted.
    pub async fn set_key_uncounted(
        &self,
        id: i64,
        since: Option<SystemTime>,
    ) -> Result<bool, StoreError> {
        let since = since.map(millis);
        match &*self.backend {
            Backend::Sqlite(db) => db.set_key_uncounted(id, since).await,
            Backend::Postgres(db) => db.set_key_uncounted(id, since).await,
        }
    }

    /// Sets the time from which a request of a key in the project that is not
    /// counted stops the keys that are in it now. Returns the project's id, or
    /// `StoreError::NoSuchProject`.
    pub async fn set_project_uncounted(
        &self,
        name: &str,
        since: Option<SystemTime>,
    ) -> Result<i64, StoreError> {
        let since = since.map(millis);
        let found = match &*self.backend {
            Backend::Sqlite(db) => db.set_project_uncounted(name, since).await?,
            Backend::Postgres(db) => db.set_project_uncounted(name, since).await?,
        };
        found.ok_or(StoreError::NoSuchProject)
    }
}

/// The time a stored number of milliseconds stands for; one from before 1970
/// counts as 1970, as it does when it is stored.
pub(super) fn time(millis: i64) -> SystemTime {
    let millis = u64::try_from(millis).unwrap_or(0);
    UNIX_EPOCH + Duration::from_millis(millis)
}

#[cfg(test)]
mod tests;
