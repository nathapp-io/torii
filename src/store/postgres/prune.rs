//! The SQL that lets go of old ledger rows.

use super::Postgres;
use crate::store::StoreError;
use crate::store::days::DAY_MS;

/// As in SQLite. Two instances may pick the same rows; each goes once, and the
/// one that is late counts it as not deleted.
const PRUNE: &str = "DELETE FROM ledger WHERE id IN (
    SELECT l.id FROM ledger l
    WHERE l.at < $1
        AND EXISTS (SELECT 1 FROM ledger n WHERE n.key_id = l.key_id AND (n.at, n.id) > (l.at, l.id))
    ORDER BY l.at LIMIT $2)";

/// The sums of the days that are over by then. Those that another instance
/// deletes are left to it, so that neither waits for the other.
const PRUNE_DAYS: &str = "DELETE FROM key_days WHERE (key_id, day) IN (
    SELECT key_id, day FROM key_days WHERE day < $1 ORDER BY day, key_id LIMIT $2 FOR UPDATE SKIP LOCKED)";

impl Postgres {
    pub(in crate::store) async fn prune_ledger(
        &self,
        before: i64,
        most: u32,
    ) -> Result<u64, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let query = sqlx::query(PRUNE).bind(before).bind(i64::from(most));
                let gone = query.execute(&mut *conn).await?.rows_affected();
                Ok(gone)
            })
        })
        .await
    }

    /// Removes at most one batch of expired whole days.
    pub(in crate::store) async fn prune_days(
        &self,
        before: i64,
        most: u32,
    ) -> Result<u64, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let query = sqlx::query(PRUNE_DAYS)
                    .bind(before / DAY_MS)
                    .bind(i64::from(most));
                let gone = query.execute(&mut *conn).await?.rows_affected();
                Ok(gone)
            })
        })
        .await
    }
}
