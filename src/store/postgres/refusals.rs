//! The SQL of the counts of refused requests.

use sqlx::Row;

use super::{Postgres, begin};
use crate::hourly::receipts;
use crate::store::{RefusalRow, StoreError};

impl Postgres {
    /// `rows` come in one order in every instance, by hour, key and then as
    /// `Reason` lists the reasons, so that two that add to the same rows cannot
    /// deadlock. So a new reason goes to the end of that list.
    pub(in crate::store) async fn add_refusals(
        &self,
        uid: String,
        rows: Vec<RefusalRow>,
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
                        "INSERT INTO refusals (hour, key_id, reason, count)
                         SELECT * FROM unnest($1::bigint[], $2::bigint[], $3::text[], $4::bigint[])
                         ON CONFLICT (hour, key_id, reason)
                         DO UPDATE SET count = refusals.count + excluded.count",
                    )
                    .bind(rows.iter().map(|r| r.hour).collect::<Vec<_>>())
                    .bind(rows.iter().map(|r| r.key_id).collect::<Vec<_>>())
                    .bind(rows.iter().map(|r| r.reason.as_str()).collect::<Vec<_>>())
                    .bind(rows.iter().map(|r| r.count).collect::<Vec<_>>())
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query("DELETE FROM refusals WHERE hour < $1")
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

    pub(in crate::store) async fn refusals_since(
        &self,
        hour: i64,
    ) -> Result<Vec<RefusalRow>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "SELECT hour, key_id, reason, count FROM refusals WHERE hour >= $1";
                let rows = sqlx::query(sql).bind(hour).fetch_all(conn).await?;
                rows.iter()
                    .map(|row| {
                        Ok(RefusalRow {
                            hour: row.try_get(0)?,
                            key_id: row.try_get(1)?,
                            reason: row.try_get(2)?,
                            count: row.try_get(3)?,
                        })
                    })
                    .collect()
            })
        })
        .await
    }

    pub(in crate::store) async fn hourly_batch_stored(
        &self,
        uid: String,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "SELECT EXISTS (SELECT 1 FROM hourly_batches WHERE uid = $1)";
                Ok(sqlx::query_scalar(sql).bind(uid).fetch_one(conn).await?)
            })
        })
        .await
    }
}
