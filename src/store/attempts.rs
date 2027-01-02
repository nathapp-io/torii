//! The counts of attempts, which `crate::attempts` keeps.

use super::{Backend, Store, StoreError};

/// As the table holds it.
pub(crate) struct AttemptRow {
    /// Milliseconds since 1970.
    pub hour: i64,
    pub account_id: i64,
    pub came: String,
    /// The step of the time it took; 0 for none.
    pub step: i64,
    pub count: i64,
}

/// A sum over the hours that were asked for.
pub(crate) struct AttemptSum {
    pub account_id: i64,
    pub came: String,
    pub step: i64,
    pub count: i64,
}

impl Store {
    /// Adds to the stored counts, all or none, and drops those from before
    /// `oldest`.
    pub(crate) async fn add_attempts(
        &self,
        uid: String,
        rows: Vec<AttemptRow>,
        oldest: i64,
    ) -> Result<(), StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.add_attempts(uid, rows, oldest).await,
            Backend::Postgres(db) => db.add_attempts(uid, rows, oldest).await,
        }
    }

    pub(crate) async fn attempts_since(&self, hour: i64) -> Result<Vec<AttemptSum>, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.attempts_since(hour).await,
            Backend::Postgres(db) => db.attempts_since(hour).await,
        }
    }
}
