//! The SQL that lets go of old ledger rows.

use rusqlite::params;

use super::Sqlite;
use crate::store::StoreError;

/// The rows that go, found by time, each after one look for a later one of its
/// key in `ledger_by_key`.
const PRUNE: &str = "DELETE FROM ledger WHERE id IN (
    SELECT l.id FROM ledger l
    WHERE l.at < ?1
        AND EXISTS (SELECT 1 FROM ledger n WHERE n.key_id = l.key_id AND n.at > l.at)
    ORDER BY l.at LIMIT ?2)";

impl Sqlite {
    pub(in crate::store) async fn prune_ledger(
        &self,
        before: i64,
        most: u32,
    ) -> Result<u64, StoreError> {
        self.run_at_once(move |conn| Ok(conn.execute(PRUNE, params![before, most])? as u64))
            .await
    }
}
