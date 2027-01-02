//! Letting go of old rows.

use std::time::SystemTime;

use super::millis;
use crate::store::{Backend, Store, StoreError};

impl Store {
    /// Deletes at most `most` rows from before `before`, the oldest first, and
    /// returns how many it did. The newest row of each key stays, as it tells
    /// when the key was last used.
    pub(crate) async fn prune_ledger(
        &self,
        before: SystemTime,
        most: u32,
    ) -> Result<u64, StoreError> {
        let before = millis(before);
        match &*self.backend {
            Backend::Sqlite(db) => db.prune_ledger(before, most).await,
            Backend::Postgres(db) => db.prune_ledger(before, most).await,
        }
    }

    /// Removes at most one batch of expired whole days.
    pub(crate) async fn prune_days(
        &self,
        before: SystemTime,
        most: u32,
    ) -> Result<u64, StoreError> {
        let before = millis(before);
        match &*self.backend {
            Backend::Sqlite(db) => db.prune_days(before, most).await,
            Backend::Postgres(db) => db.prune_days(before, most).await,
        }
    }
}
