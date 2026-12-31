//! The SQL of the setting that stops a key's uncounted requests, and of the
//! numbers of the requests that are uncounted.

use sqlx::{AssertSqlSafe, Row};

use super::{Postgres, begin};
use crate::store::{Scope, StoreError, Uncounted};

/// The step that added the setting. A version from before it would let a
/// stopped key go on, so a database in which the setting is set may not be used
/// by one.
const STEP: i64 = 6;

/// The columns `uncounted` reads: the rows that may be billed and report no
/// token count, and those of them that report no cost. A row from before there
/// was a mark has none, so neither filter holds for it.
pub(super) const UNCOUNTED: &str = "COUNT(*) FILTER (WHERE l.billable IS TRUE
        AND COALESCE(l.input_tokens, l.output_tokens,
                     l.cache_read_tokens, l.cache_write_tokens) IS NULL),
    COUNT(*) FILTER (WHERE l.billable IS TRUE AND l.cost_usd IS NULL)";

impl Postgres {
    /// `of` holds at least one scope and start time, in milliseconds. `except`
    /// lists the uids to leave out.
    pub(in crate::store) async fn uncounted(
        &self,
        of: Vec<(Scope, i64)>,
        except: Vec<String>,
    ) -> Result<Vec<Uncounted>, StoreError> {
        let mut values = Vec::new();
        // One select for each pair, numbered to keep their order.
        let selects: Vec<String> = of
            .into_iter()
            .enumerate()
            .map(|(n, (scope, since))| {
                // `$1` is the list of uids.
                let id_at = values.len() + 2;
                let (of_scope, id) = scope.condition(&format!("${id_at}"));
                values.extend([id, since]);
                let start = id_at + 1;
                format!(
                    "SELECT {UNCOUNTED}, {n} AS n FROM ledger l
                     WHERE {of_scope} AND l.at >= ${start}
                         AND l.uid NOT IN (SELECT unnest($1::text[]))"
                )
            })
            .collect();
        let sql = format!("{} ORDER BY n", selects.join(" UNION ALL "));
        self.run(move |conn| {
            Box::pin(async move {
                let query = sqlx::query(AssertSqlSafe(sql)).bind(except);
                let query = values
                    .into_iter()
                    .fold(query, |query, value| query.bind(value));
                let rows = query.fetch_all(conn).await?;
                rows.iter()
                    .map(|row| {
                        let count = |column| row.try_get::<i64, _>(column).map(i64::unsigned_abs);
                        Ok(Uncounted {
                            tokens: count(0)?,
                            cost: count(1)?,
                        })
                    })
                    .collect()
            })
        })
        .await
    }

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
