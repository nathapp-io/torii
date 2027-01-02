//! Reports read far more than other calls, so only a few run at once.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::Semaphore;

use super::ledger::millis;
use super::{Backend, GroupBy, KeyUse, ReportOf, ReportRow, Step, StepRow, Store, StoreError};

pub(super) const AT_ONCE: usize = 2;
/// How many tags or models of a history have rows of their own. Callers choose
/// the first and providers the second, so there may be any number of either.
pub(super) const MOST_GROUPS: u32 = 200;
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
        self.usage(by, None, since, ReportOf::default()).await
    }

    /// `report` of the requests that `of` asks for. With `then` there is a row
    /// for each pair of groups that has a request, ordered by the name of the
    /// first and then of the second.
    pub async fn usage(
        &self,
        by: GroupBy,
        then: Option<GroupBy>,
        since: SystemTime,
        of: ReportOf,
    ) -> Result<Vec<ReportRow>, StoreError> {
        self.in_turn(move |backend| async move {
            let since = millis(since);
            match &*backend {
                Backend::Sqlite(db) => db.report(by, then, since, of, None).await,
                Backend::Postgres(db) => db.report(by, then, since, of, None).await,
            }
        })
        .await
        .map(|rows| rows.into_iter().map(|(_, row)| row).collect())
    }

    /// `report` split by `step`, ordered by group name and then time. Steps
    /// without a request are left out. Of the keys that are in `project` now,
    /// deleted ones included, when it is given. All but the `MOST_GROUPS` most
    /// used tags or models are one group, whose name is empty.
    pub async fn history(
        &self,
        by: GroupBy,
        since: SystemTime,
        step: Step,
        project: Option<i64>,
    ) -> Result<Vec<StepRow>, StoreError> {
        let rows = self.in_turn(move |backend| async move {
            let since = millis(since);
            let of = ReportOf {
                project,
                ..ReportOf::default()
            };
            match &*backend {
                Backend::Sqlite(db) => db.report(by, None, since, of, Some(step)).await,
                Backend::Postgres(db) => db.report(by, None, since, of, Some(step)).await,
            }
        });
        let rows = rows.await?.into_iter().map(|(start, row)| StepRow {
            start: UNIX_EPOCH + Duration::from_millis(start.unsigned_abs()),
            row,
        });
        Ok(rows.collect())
    }

    /// Totals per key, deleted ones included, ordered by id.
    pub async fn use_by_key(&self, since: SystemTime) -> Result<Vec<KeyUse>, StoreError> {
        let rows = self.use_by_key_with_picos(since).await?;
        Ok(rows.into_iter().map(|(used, _)| used).collect())
    }

    /// Keep report dollars alongside the sum of individually rounded charges for limits.
    pub(crate) async fn use_by_key_with_picos(
        &self,
        since: SystemTime,
    ) -> Result<Vec<(KeyUse, f64)>, StoreError> {
        self.in_turn(move |backend| async move {
            match &*backend {
                Backend::Sqlite(db) => db.use_by_key(millis(since)).await,
                Backend::Postgres(db) => db.use_by_key(millis(since)).await,
            }
        })
        .await
    }

    /// Takes every turn, so that reports wait until what is returned is
    /// dropped.
    #[cfg(test)]
    pub(crate) async fn hold_reports(&self) -> tokio::sync::OwnedSemaphorePermit {
        let turns = self.reports.clone();
        turns.acquire_many_owned(AT_ONCE as u32).await.unwrap()
    }

    /// Runs `read` once a report may start.
    pub(super) async fn in_turn<T, F>(
        &self,
        read: impl FnOnce(Arc<Backend>) -> F,
    ) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, StoreError>> + Send + 'static,
    {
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
        let read = read(self.backend.clone());
        // In a task of its own, which keeps the turn for as long as the
        // database works, also when the caller has left.
        let report = tokio::spawn(async move {
            let _turn = turn;
            read.await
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
