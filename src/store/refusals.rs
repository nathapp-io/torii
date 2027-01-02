//! The counts of refused requests, which `crate::refusals` keeps.

use super::{Backend, Store, StoreError};

/// As the table holds it.
pub(crate) struct RefusalRow {
    /// Milliseconds since 1970.
    pub hour: i64,
    /// 0 for no key.
    pub key_id: i64,
    pub reason: String,
    pub count: i64,
}

impl Store {
    /// Adds to the stored counts, all or none, and drops those from before
    /// `oldest`.
    pub(crate) async fn add_refusals(
        &self,
        uid: String,
        rows: Vec<RefusalRow>,
        oldest: i64,
    ) -> Result<(), StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.add_refusals(uid, rows, oldest).await,
            Backend::Postgres(db) => db.add_refusals(uid, rows, oldest).await,
        }
    }

    pub(crate) async fn prune_refusals(&self, oldest: i64) -> Result<(), StoreError> {
        self.add_refusals(String::new(), Vec::new(), oldest).await
    }

    pub(crate) async fn refusals_since(&self, hour: i64) -> Result<Vec<RefusalRow>, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.refusals_since(hour).await,
            Backend::Postgres(db) => db.refusals_since(hour).await,
        }
    }

    /// Whether the batch of counts with that uid, of refusals or of attempts,
    /// was stored.
    pub(crate) async fn hourly_batch_stored(&self, uid: String) -> Result<bool, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.hourly_batch_stored(uid).await,
            Backend::Postgres(db) => db.hourly_batch_stored(uid).await,
        }
    }
}
