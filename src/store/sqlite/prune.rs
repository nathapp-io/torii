//! The SQL that lets go of old ledger rows.

use rusqlite::params;

use super::Sqlite;
use crate::store::StoreError;
use crate::store::days::DAY_MS;

/// The rows that go, found by time, each after one look for a later one of its
/// key in `ledger_by_key`.
const PRUNE: &str = "DELETE FROM ledger WHERE id IN (
    SELECT l.id FROM ledger l
    WHERE l.at < ?1
        AND EXISTS (SELECT 1 FROM ledger n WHERE n.key_id = l.key_id AND (n.at, n.id) > (l.at, l.id))
    ORDER BY l.at LIMIT ?2)";

/// The sums of the days that are over by then.
const PRUNE_DAYS: &str = "DELETE FROM key_days WHERE (key_id, day) IN (
    SELECT key_id, day FROM key_days WHERE day < ?1 ORDER BY day, key_id LIMIT ?2)";

impl Sqlite {
    pub(in crate::store) async fn prune_ledger(
        &self,
        before: i64,
        most: u32,
    ) -> Result<u64, StoreError> {
        self.run_at_once(move |conn| {
            let gone = conn.execute(PRUNE, params![before, most])?;
            Ok(gone as u64)
        })
        .await
    }

    /// Removes at most one batch of expired whole days.
    pub(in crate::store) async fn prune_days(
        &self,
        before: i64,
        most: u32,
    ) -> Result<u64, StoreError> {
        self.run_at_once(move |conn| {
            let gone = conn.execute(PRUNE_DAYS, params![before / DAY_MS, most])?;
            Ok(gone as u64)
        })
        .await
    }
}
