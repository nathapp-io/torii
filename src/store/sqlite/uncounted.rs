//! The SQL of the setting that stops a key's uncounted requests, and of the
//! numbers of the requests that are uncounted.

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::Sqlite;
use crate::store::{Scope, StoreError, Uncounted};

/// The step that added the setting. A version from before it would let a
/// stopped key go on, so a database in which the setting is set may not be used
/// by one.
const STEP: i64 = 8;

/// The columns `uncounted` reads: the rows that may be billed and report no
/// token count, and those of them that report no cost. A row from before there
/// was a mark has none, so neither filter holds for it.
pub(in crate::store) const UNCOUNTED: &str = "COUNT(*) FILTER (WHERE l.billable = 1
        AND COALESCE(l.input_tokens, l.output_tokens,
                     l.cache_read_tokens, l.cache_write_tokens) IS NULL),
    COUNT(*) FILTER (WHERE l.billable = 1 AND l.cost_usd IS NULL)";

impl Sqlite {
    /// `of` holds at least one scope and start time, in milliseconds. `except`
    /// lists the uids to leave out.
    pub(in crate::store) async fn uncounted(
        &self,
        of: Vec<(Scope, i64)>,
        except: Vec<String>,
    ) -> Result<Vec<Uncounted>, StoreError> {
        let except = serde_json::to_string(&except)?;
        self.run(move |conn| {
            // Stay below SQLite's 500 compound terms and 999 legacy bind
            // parameters. Every batch shares a snapshot and the same excluded
            // queue uids, so order and queue deduplication are unchanged.
            let tx = conn.transaction()?;
            let mut result = Vec::with_capacity(of.len());
            for batch in of.chunks(400) {
                let mut values = vec![Value::from(except.clone())];
                // One select for each pair, numbered to keep their order.
                let selects: Vec<String> = batch
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(n, (scope, since))| {
                        let id_at = values.len() + 1;
                        let (of_scope, id) = scope.condition(&format!("?{id_at}"));
                        values.extend([Value::from(id), Value::from(since)]);
                        let start = id_at + 1;
                        // Rows from before there were uids have none.
                        format!(
                            "SELECT {n} AS n, {UNCOUNTED} FROM ledger l
                         WHERE {of_scope} AND l.at >= ?{start}
                             AND (l.uid IS NULL
                                 OR l.uid NOT IN (SELECT value FROM json_each(?1)))"
                        )
                    })
                    .collect();
                let sql = format!("{} ORDER BY n", selects.join(" UNION ALL "));
                let mut statement = tx.prepare(&sql)?;
                let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
                    let count = |column| row.get::<_, i64>(column).map(i64::unsigned_abs);
                    Ok(Uncounted {
                        tokens: count(1)?,
                        cost: count(2)?,
                    })
                })?;
                result.extend(rows.collect::<Result<Vec<_>, _>>()?);
            }
            tx.commit()?;
            Ok(result)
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
            // Immediate, so the mark is raised with the setting or not at all.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE gateway_keys SET uncounted_since = ?2 WHERE id = ?1 AND deleted = 0",
                params![id, since],
            )?;
            if changed > 0 && since.is_some() {
                raise_mark(&tx)?;
            }
            tx.commit()?;
            Ok(changed > 0)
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
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sql = "UPDATE projects SET uncounted_since = ?2 WHERE name = ?1 AND deleted = 0
                 RETURNING id";
            let id = tx
                .query_row(sql, params![name, since], |row| row.get(0))
                .optional()?;
            if id.is_some() && since.is_some() {
                raise_mark(&tx)?;
            }
            tx.commit()?;
            Ok(id)
        })
        .await
    }
}

/// Raises the mark to the number of the step that added the setting, when it
/// is lower: nothing is lowered, and a mark that cannot be read is left as it
/// is, as no build uses a database whose mark it cannot read.
fn raise_mark(conn: &Connection) -> Result<(), StoreError> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE name = 'oldest_compatible'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let value = stored.as_deref().and_then(|text| text.parse::<i64>().ok());
    if !value.is_some_and(|value| value < STEP) {
        return Ok(());
    }
    conn.execute(
        "UPDATE meta SET value = ?1 WHERE name = 'oldest_compatible'",
        params![STEP.to_string()],
    )?;
    Ok(())
}
