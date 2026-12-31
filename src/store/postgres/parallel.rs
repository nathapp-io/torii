//! The SQL of the caps that keys and projects have of their own.

use super::schema::{TIMES_STEP, raise_mark};
use super::{Postgres, begin};
use crate::store::StoreError;

impl Postgres {
    /// Returns false when there is no such key.
    pub(in crate::store) async fn set_key_parallel(
        &self,
        id: i64,
        cap: Option<i64>,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                let sql = "UPDATE gateway_keys SET parallel = $2 WHERE id = $1 AND NOT deleted";
                let done = sqlx::query(sql)
                    .bind(id)
                    .bind(cap)
                    .execute(&mut *tx)
                    .await?;
                let changed = done.rows_affected() > 0;
                if changed && cap.is_some() {
                    raise_mark(&mut tx, TIMES_STEP).await?;
                }
                tx.commit().await?;
                Ok(changed)
            })
        })
        .await
    }

    /// The project's id, or `None` when there is no such project.
    pub(in crate::store) async fn set_project_parallel(
        &self,
        name: &str,
        cap: Option<i64>,
    ) -> Result<Option<i64>, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                let id: Option<i64> = sqlx::query_scalar(
                    "UPDATE projects SET parallel = $2 WHERE name = $1 AND NOT deleted
                     RETURNING id",
                )
                .bind(name)
                .bind(cap)
                .fetch_optional(&mut *tx)
                .await?;
                if id.is_some() && cap.is_some() {
                    raise_mark(&mut tx, TIMES_STEP).await?;
                }
                tx.commit().await?;
                Ok(id)
            })
        })
        .await
    }
}
