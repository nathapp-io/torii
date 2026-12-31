//! The SQL of the counts of refused requests.

use sqlx::Row;

use super::{Postgres, begin};
use crate::store::{RefusalRow, StoreError};

impl Postgres {
    /// `rows` come in one order in every instance, by hour, key and then as
    /// `Reason` lists the reasons, so that two that add to the same rows cannot
    /// deadlock. So a new reason goes to the end of that list.
    pub(in crate::store) async fn add_refusals(
        &self,
        rows: Vec<RefusalRow>,
        oldest: i64,
    ) -> Result<(), StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                for row in rows {
                    sqlx::query(
                        "INSERT INTO refusals (hour, key_id, reason, count)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (hour, key_id, reason)
                         DO UPDATE SET count = refusals.count + excluded.count",
                    )
                    .bind(row.hour)
                    .bind(row.key_id)
                    .bind(row.reason)
                    .bind(row.count)
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query("DELETE FROM refusals WHERE hour < $1")
                    .bind(oldest)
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
}
