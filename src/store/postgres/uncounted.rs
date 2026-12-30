//! The SQL of the setting that stops a key's uncounted requests.

use super::{Postgres, begin};
use crate::store::StoreError;

/// The step that added the setting. A version from before it would let a
/// stopped key go on, so a database in which the setting is set may not be used
/// by one.
const STEP: i64 = 6;

impl Postgres {
    /// Returns false when there is no such key, or it is deleted.
    pub(in crate::store) async fn set_key_uncounted(
        &self,
        id: i64,
        since: Option<i64>,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                let done = sqlx::query(
                    "UPDATE gateway_keys SET uncounted_since = $2 WHERE id = $1 AND NOT deleted",
                )
                .bind(id)
                .bind(since)
                .execute(&mut *tx)
                .await?;
                let changed = done.rows_affected() > 0;
                if changed && since.is_some() {
                    raise_mark(&mut tx).await?;
                }
                tx.commit().await?;
                Ok(changed)
            })
        })
        .await
    }

    /// The project's id, or `None` when there is no such project.
    pub(in crate::store) async fn set_project_uncounted(
        &self,
        name: &str,
        since: Option<i64>,
    ) -> Result<Option<i64>, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                let id: Option<i64> = sqlx::query_scalar(
                    "UPDATE projects SET uncounted_since = $2 WHERE name = $1 AND NOT deleted
                     RETURNING id",
                )
                .bind(name)
                .bind(since)
                .fetch_optional(&mut *tx)
                .await?;
                if id.is_some() && since.is_some() {
                    raise_mark(&mut tx).await?;
                }
                tx.commit().await?;
                Ok(id)
            })
        })
        .await
    }
}

/// Raises the mark to the number of the step that added the setting, when it
/// is lower: nothing is lowered, and a mark that cannot be read is left as it
/// is, as no build uses a database whose mark it cannot read.
async fn raise_mark(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<(), StoreError> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT value FROM meta WHERE name = 'oldest_compatible' FOR UPDATE")
            .fetch_optional(&mut **tx)
            .await?;
    let value = stored.as_deref().and_then(|text| text.parse::<i64>().ok());
    if !value.is_some_and(|value| value < STEP) {
        return Ok(());
    }
    sqlx::query("UPDATE meta SET value = $1 WHERE name = 'oldest_compatible'")
        .bind(STEP.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
