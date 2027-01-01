//! The SQL of the setting that stops a key's uncounted requests, and of the
//! numbers of the requests that are uncounted.

use super::schema::raise_mark;
use super::{Postgres, begin};
use crate::store::days::OF_UNCOUNTED;
use crate::store::{Scope, StoreError, Uncounted};

/// The step that added the setting. A version from before it would let a
/// stopped key go on, so a database in which the setting is set may not be used
/// by one.
const STEP: i64 = 6;

/// The columns `uncounted` reads: the rows that may be billed and report no
/// token count, those that have no cost, and of these the ones that do report
/// tokens. A row from before there was a mark has none, so it is in no number.
pub(in crate::store) const UNCOUNTED: &str = "COUNT(*) FILTER (WHERE l.billable IS TRUE
        AND COALESCE(l.input_tokens, l.output_tokens,
                     l.cache_read_tokens, l.cache_write_tokens) IS NULL),
    COUNT(*) FILTER (WHERE l.billable IS TRUE AND l.cost_usd IS NULL),
    COUNT(*) FILTER (WHERE l.billable IS TRUE AND l.cost_usd IS NULL
        AND COALESCE(l.input_tokens, l.output_tokens,
                     l.cache_read_tokens, l.cache_write_tokens) IS NOT NULL)";

impl Postgres {
    /// `of` holds at least one scope and start time, in milliseconds. `except`
    /// lists the uids to leave out.
    pub(in crate::store) async fn uncounted(
        &self,
        of: Vec<(Scope, i64)>,
        except: Vec<String>,
    ) -> Result<Vec<Uncounted>, StoreError> {
        let sums = self.sums(of, except, OF_UNCOUNTED, UNCOUNTED).await?;
        Ok(sums.into_iter().map(Uncounted::of).collect())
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
                    raise_mark(&mut tx, STEP).await?;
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
                    raise_mark(&mut tx, STEP).await?;
                }
                tx.commit().await?;
                Ok(id)
            })
        })
        .await
    }
}
