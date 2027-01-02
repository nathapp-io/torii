//! The SQL of the counts of attempts.

use rusqlite::{TransactionBehavior, params};

use super::Sqlite;
use crate::hourly::receipts;
use crate::store::{AttemptRow, AttemptSum, StoreError};

impl Sqlite {
    pub(in crate::store) async fn add_attempts(
        &self,
        uid: String,
        rows: Vec<AttemptRow>,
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
                    "INSERT INTO attempts (hour, account_id, came, step, count)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (hour, account_id, came, step)
                     DO UPDATE SET count = count + excluded.count",
                )?;
                for row in &rows {
                    statement.execute(params![
                        row.hour,
                        row.account_id,
                        row.came,
                        row.step,
                        row.count
                    ])?;
                }
            }
            tx.execute("DELETE FROM attempts WHERE hour < ?1", params![oldest])?;
            tx.execute(
                "DELETE FROM hourly_batches WHERE hour < ?1",
                params![kept_from],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub(in crate::store) async fn attempts_since(
        &self,
        hour: i64,
    ) -> Result<Vec<AttemptSum>, StoreError> {
        self.run(move |conn| {
            let mut statement = conn.prepare(
                "SELECT account_id, came, step, SUM(count) FROM attempts WHERE hour >= ?1
                 GROUP BY account_id, came, step",
            )?;
            let rows = statement.query_map(params![hour], |row| {
                Ok(AttemptSum {
                    account_id: row.get(0)?,
                    came: row.get(1)?,
                    step: row.get(2)?,
                    count: row.get(3)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }
}
