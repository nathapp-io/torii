//! The SQL of the counts of refused requests.

use rusqlite::{TransactionBehavior, params};

use super::Sqlite;
use crate::hourly::receipts;
use crate::store::{RefusalRow, StoreError};

impl Sqlite {
    pub(in crate::store) async fn add_refusals(
        &self,
        uid: String,
        rows: Vec<RefusalRow>,
        oldest: i64,
    ) -> Result<(), StoreError> {
        self.run_at_once(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (written, kept_from) = receipts(oldest);
            if !rows.is_empty()
                && tx.execute(
                    "INSERT INTO hourly_batches (uid, hour) VALUES (?1, ?2) ON CONFLICT (uid) DO NOTHING",
                    params![uid, written],
                )? == 1
            {
                let mut statement = tx.prepare(
                    "INSERT INTO refusals (hour, key_id, reason, count) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (hour, key_id, reason)
                     DO UPDATE SET count = count + excluded.count",
                )?;
                for row in &rows {
                    statement.execute(params![row.hour, row.key_id, row.reason, row.count])?;
                }
            }
            tx.execute("DELETE FROM refusals WHERE hour < ?1", params![oldest])?;
            tx.execute(
                "DELETE FROM hourly_batches WHERE hour < ?1",
                params![kept_from],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub(in crate::store) async fn refusals_since(
        &self,
        hour: i64,
    ) -> Result<Vec<RefusalRow>, StoreError> {
        self.run(move |conn| {
            let mut statement =
                conn.prepare("SELECT hour, key_id, reason, count FROM refusals WHERE hour >= ?1")?;
            let rows = statement.query_map(params![hour], |row| {
                Ok(RefusalRow {
                    hour: row.get(0)?,
                    key_id: row.get(1)?,
                    reason: row.get(2)?,
                    count: row.get(3)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(in crate::store) async fn hourly_batch_stored(
        &self,
        uid: String,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            let sql = "SELECT EXISTS (SELECT 1 FROM hourly_batches WHERE uid = ?1)";
            Ok(conn.query_row(sql, params![uid], |row| row.get(0))?)
        })
        .await
    }
}
