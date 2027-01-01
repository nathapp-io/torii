//! The SQL of the usage ledger.

use rusqlite::types::Value;
use rusqlite::{Connection, Row, TransactionBehavior, params};

use super::Sqlite;
use super::uncounted::UNCOUNTED;
use crate::store::ledger::{integer, millis, most_used};
use crate::store::queue::Queued;
use crate::store::{GroupBy, KeyUse, ReportRow, Scope, Step, StoreError, Totals, Uncounted};

/// The columns `totals` reads. `TOTAL` is a float that cannot overflow.
pub(in crate::store) const TOTALS: &str = "COUNT(*),
    TOTAL(l.input_tokens) + TOTAL(l.output_tokens)
        + TOTAL(l.cache_read_tokens) + TOTAL(l.cache_write_tokens),
    TOTAL(l.cost_usd)";

/// What a report reads after `TOTALS`, to tell how much of a cost is missing.
/// The limit check has no use for it.
const PRICING: &str = "COUNT(*) FILTER (WHERE COALESCE(l.input_tokens, l.output_tokens,
        l.cache_read_tokens, l.cache_write_tokens) IS NOT NULL),
    COUNT(*) FILTER (WHERE COALESCE(l.input_tokens, l.output_tokens,
        l.cache_read_tokens, l.cache_write_tokens) IS NOT NULL AND l.cost_usd IS NULL)";

/// What a report reads after `PRICING`: the requests that `UNCOUNTED` counts
/// toward tokens. A row from before there was a mark is judged by its reply.
/// Not in `TOTALS`, as no index holds the mark and every limit check reads those.
const UNREPORTED: &str = "COUNT(*) FILTER (WHERE COALESCE(l.billable = 1,
        l.status BETWEEN 200 AND 299 AND l.wire <> 'opaque')
    AND COALESCE(l.input_tokens, l.output_tokens,
                 l.cache_read_tokens, l.cache_write_tokens) IS NULL)";

impl Sqlite {
    /// Stores the rows, all or none, ignoring a uid that is already stored.
    pub(in crate::store) async fn insert_rows(&self, rows: &[Queued]) -> Result<(), StoreError> {
        let rows = rows.to_vec();
        self.run_at_once(move |conn| insert(conn, &rows)).await
    }

    /// `of` holds at least one scope and start time, in milliseconds. `except`
    /// lists the uids to leave out.
    pub(in crate::store) async fn totals(
        &self,
        of: Vec<(Scope, i64)>,
        except: Vec<String>,
    ) -> Result<Vec<Totals>, StoreError> {
        let except = serde_json::to_string(&except)?;
        self.run(move |conn| {
            let mut values = vec![Value::from(except)];
            // One select for each pair, numbered to keep their order.
            let selects: Vec<String> = of
                .into_iter()
                .enumerate()
                .map(|(n, (scope, since))| {
                    let id_at = values.len() + 1;
                    let (of_scope, id) = scope.condition(&format!("?{id_at}"));
                    values.extend([Value::from(id), Value::from(since)]);
                    let start = id_at + 1;
                    // Rows from before there were uids have none.
                    format!(
                        "SELECT {n} AS n, {TOTALS} FROM ledger l
                         WHERE {of_scope} AND l.at >= ?{start}
                             AND (l.uid IS NULL
                                 OR l.uid NOT IN (SELECT value FROM json_each(?1)))"
                    )
                })
                .collect();
            let sql = format!("{} ORDER BY n", selects.join(" UNION ALL "));
            let mut statement = conn.prepare(&sql)?;
            let rows =
                statement.query_map(rusqlite::params_from_iter(values), |row| totals(row, 1))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    /// Each row with the start of its step, which is 0 for a report that is
    /// not split.
    pub(in crate::store) async fn report(
        &self,
        by: GroupBy,
        since: i64,
        project: Option<i64>,
        step: Option<Step>,
    ) -> Result<Vec<(i64, ReportRow)>, StoreError> {
        // Fixed text only: nothing from a caller goes into the statement.
        let (name, key) = match by {
            GroupBy::Key => (
                "CASE WHEN k.deleted THEN k.label || ' (deleted)'
                     ELSE COALESCE(k.label, '#' || l.key_id) END",
                "l.key_id",
            ),
            GroupBy::Provider => ("l.provider", "l.provider"),
            GroupBy::Account => (
                "CASE WHEN a.deleted THEN a.provider || '/' || a.name || ' (deleted)'
                     ELSE COALESCE(a.provider || '/' || a.name, '#' || l.account_id, '-') END",
                "l.account_id",
            ),
            GroupBy::Model => ("COALESCE(l.model, '-')", "l.model"),
            GroupBy::Tag => ("COALESCE(l.tag, '-')", "l.tag"),
            GroupBy::Project => (
                "CASE WHEN p.deleted THEN p.name || ' (deleted)'
                     ELSE COALESCE(p.name, '-') END",
                "p.id",
            ),
        };
        let mut values = vec![since];
        let of_project = project.map_or_else(String::new, |id| {
            let (of_scope, id) = Scope::Project(id).condition("?2");
            values.push(id);
            format!("AND {of_scope}")
        });
        let (start, split) = match step {
            Some(step) => (step.sql(), format!(", {}", step.sql())),
            None => ("0".to_string(), String::new()),
        };
        let sql = format!(
            "SELECT {name} AS name, {TOTALS}, {PRICING}, {UNREPORTED},
                 {start} AS step
             FROM ledger l
             LEFT JOIN gateway_keys k ON k.id = l.key_id
             LEFT JOIN accounts a ON a.id = l.account_id
             LEFT JOIN projects p ON p.id = k.project_id
             WHERE l.at >= ?1 {of_project}
             GROUP BY {key}{split}
             ORDER BY name, step"
        );
        let sql = match step.is_some() && by.is_unbounded() {
            true => most_used(&sql, ""),
            false => sql,
        };
        self.run(move |conn| {
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
                let count = |column| row.get::<_, i64>(column).map(i64::unsigned_abs);
                let report = ReportRow {
                    group: row.get(0)?,
                    totals: totals(row, 1)?,
                    counted: count(4)?,
                    unpriced: count(5)?,
                    unknown_usage: count(6)?,
                };
                Ok((row.get(7)?, report))
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(in crate::store) async fn use_by_key(&self, since: i64) -> Result<Vec<KeyUse>, StoreError> {
        let sql = format!(
            "SELECT l.key_id, k.project_id, {TOTALS}, {PRICING}, {UNCOUNTED}
             FROM ledger l
             JOIN gateway_keys k ON k.id = l.key_id
             WHERE l.at >= ?1
             GROUP BY l.key_id, k.project_id
             ORDER BY l.key_id"
        );
        self.run(move |conn| {
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(params![since], |row| {
                let count = |column| row.get::<_, i64>(column).map(i64::unsigned_abs);
                Ok(KeyUse {
                    key_id: row.get(0)?,
                    project_id: row.get(1)?,
                    totals: totals(row, 2)?,
                    counted: count(5)?,
                    unpriced: count(6)?,
                    uncounted: Uncounted {
                        tokens: count(7)?,
                        cost: count(8)?,
                        unpriced: count(9)?,
                    },
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }
}

/// One transaction for all the rows.
fn insert(conn: &mut Connection, rows: &[Queued]) -> Result<(), StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        let mut statement = tx.prepare(
            "INSERT INTO ledger (at, key_id, tag, provider, account_id, wire, model, status,
                 latency_ms, completed, input_tokens, output_tokens, cache_read_tokens,
                 cache_write_tokens, cost_usd, billable, uid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                 ?17)
             ON CONFLICT (uid) DO NOTHING",
        )?;
        for Queued { uid, row } in rows {
            statement.execute(params![
                millis(row.at),
                row.key_id,
                row.tag,
                row.provider,
                row.account_id,
                row.wire.name(),
                row.model,
                row.status,
                integer(row.latency_ms),
                row.completed,
                row.usage.input.map(integer),
                row.usage.output.map(integer),
                row.usage.cache_read.map(integer),
                row.usage.cache_write.map(integer),
                row.cost_usd,
                row.billable,
                uid,
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Reads the `TOTALS` columns, the first of them at `start`.
fn totals(row: &Row<'_>, start: usize) -> rusqlite::Result<Totals> {
    let count = |column| row.get::<_, i64>(column).map(i64::unsigned_abs);
    Ok(Totals {
        requests: count(start)?,
        tokens: row.get::<_, f64>(start + 1)? as u64,
        cost_usd: row.get(start + 2)?,
    })
}
