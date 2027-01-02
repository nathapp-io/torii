//! The SQL of the counts of attempts.

use sqlx::Row;

use super::{Postgres, begin};
use crate::hourly::receipts;
use crate::store::{AttemptRow, AttemptSum, StoreError};

impl Postgres {
    /// `rows` come in one order in every instance: by hour, account, then as
    /// `Came` lists what came, and the step. So two that add to the same rows
    /// cannot deadlock.
    pub(in crate::store) async fn add_attempts(
        &self,
        uid: String,
        rows: Vec<AttemptRow>,
        oldest: i64,
    ) -> Result<(), StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                let (written, kept_from) = receipts(oldest);
                if !rows.is_empty()
                    && sqlx::query(
                        "INSERT INTO hourly_batches (uid, hour) VALUES ($1, $2) ON CONFLICT (uid) DO NOTHING",
                    )
                    .bind(uid)
                    .bind(written)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected() == 1
                {
                    sqlx::query(
                        "INSERT INTO attempts (hour, account_id, came, step, count)
                         SELECT * FROM unnest($1::bigint[], $2::bigint[], $3::text[], $4::bigint[], $5::bigint[])
                         ON CONFLICT (hour, account_id, came, step)
                         DO UPDATE SET count = attempts.count + excluded.count",
                    )
                    .bind(rows.iter().map(|r| r.hour).collect::<Vec<_>>())
                    .bind(rows.iter().map(|r| r.account_id).collect::<Vec<_>>())
                    .bind(rows.iter().map(|r| r.came.as_str()).collect::<Vec<_>>())
                    .bind(rows.iter().map(|r| r.step).collect::<Vec<_>>())
                    .bind(rows.iter().map(|r| r.count).collect::<Vec<_>>())
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query("DELETE FROM attempts WHERE hour < $1")
                    .bind(oldest)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM hourly_batches WHERE hour < $1")
                    .bind(kept_from)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok(())
            })
        })
        .await
    }

    pub(in crate::store) async fn attempts_since(
        &self,
        hour: i64,
    ) -> Result<Vec<AttemptSum>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "SELECT account_id, came, step, SUM(count)::bigint FROM attempts
                           WHERE hour >= $1 GROUP BY account_id, came, step";
                let rows = sqlx::query(sql).bind(hour).fetch_all(conn).await?;
                rows.iter()
                    .map(|row| {
                        Ok(AttemptSum {
                            account_id: row.try_get(0)?,
                            came: row.try_get(1)?,
                            step: row.try_get(2)?,
                            count: row.try_get(3)?,
                        })
                    })
                    .collect()
            })
        })
        .await
    }
}
