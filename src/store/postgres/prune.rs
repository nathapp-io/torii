//! The SQL that lets go of old ledger rows.

use super::Postgres;
use crate::store::StoreError;

/// As in SQLite. Two instances may pick the same rows; each goes once, and the
/// one that is late counts it as not deleted.
const PRUNE: &str = "DELETE FROM ledger WHERE id IN (
    SELECT l.id FROM ledger l
    WHERE l.at < $1
        AND EXISTS (SELECT 1 FROM ledger n WHERE n.key_id = l.key_id AND n.at > l.at)
    ORDER BY l.at LIMIT $2)";

impl Postgres {
    pub(in crate::store) async fn prune_ledger(
        &self,
        before: i64,
        most: u32,
    ) -> Result<u64, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let query = sqlx::query(PRUNE).bind(before).bind(i64::from(most));
                Ok(query.execute(conn).await?.rows_affected())
            })
        })
        .await
    }
}
