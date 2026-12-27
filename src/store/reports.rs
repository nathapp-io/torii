//! Reports read far more than other calls, so only a few run at once.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::Semaphore;

use super::ledger::millis;
use super::{Backend, GroupBy, ReportRow, Store, StoreError};

pub(super) const AT_ONCE: usize = 2;
/// How long a report waits for its turn. The CLI waits longer than this and
/// the report together.
pub(crate) const TURN_WAIT: Duration = Duration::from_secs(20);
/// How long a report waits for the rows just recorded to be stored.
pub(crate) const FLUSH_WAIT: Duration = Duration::from_secs(1);

impl Store {
    /// Totals per group, ordered by group name. A request with no value for the
    /// grouping is in the group `-`.
    pub async fn report(
        &self,
        by: GroupBy,
        since: SystemTime,
    ) -> Result<Vec<ReportRow>, StoreError> {
        // Before any call to the database, so that a report that waits holds
        // no connection.
        let turn = self.reports.clone().acquire_owned();
        let turn = tokio::time::timeout(self.report_wait, turn)
            .await
            .map_err(|_| StoreError::ReportsBusy)?
            .map_err(|_| StoreError::Cancelled)?;
        // So that a request that has just ended shows. A report of what is
        // stored is still given when that takes too long.
        self.flush(FLUSH_WAIT).await;
        let backend = self.backend.clone();
        // In a task of its own, which keeps the turn for as long as the
        // database works, also when the caller has left.
        let report = tokio::spawn(async move {
            let _turn = turn;
            match &*backend {
                Backend::Sqlite(db) => db.report(by, millis(since)).await,
                Backend::Postgres(db) => db.report(by, millis(since)).await,
            }
        });
        report.await.unwrap_or_else(|error| {
            Err(match error.is_panic() {
                true => StoreError::Panicked,
                false => StoreError::Cancelled,
            })
        })
    }
}

/// The turns of a new store.
pub(super) fn turns() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(AT_ONCE))
}

#[cfg(test)]
mod tests;
