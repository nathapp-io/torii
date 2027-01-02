//! The SQL of the usage ledger.

use rusqlite::types::Value;
use rusqlite::{Connection, Row, TransactionBehavior, params};

use super::Sqlite;
use super::uncounted::UNCOUNTED;
use crate::store::days::{Dialect, OF_TOTALS, PAIRS_AT_ONCE, Part, add_up, statement};
use crate::store::ledger::{Bound, integer, millis, most_used};
use crate::store::queue::Queued;
use crate::store::{
    GroupBy, KeyUse, ReportOf, ReportRow, Scope, Step, StoreError, Totals, Uncounted,
};

/// The columns `totals` reads. `TOTAL` is a float that cannot overflow.
pub(in crate::store) const TOTALS: &str = "COUNT(*),
    TOTAL(l.input_tokens) + TOTAL(l.output_tokens)
        + TOTAL(l.cache_read_tokens) + TOTAL(l.cache_write_tokens),
    TOTAL(l.cost_usd)";

const LIMIT_TOTALS: &str = "COUNT(*),
    TOTAL(l.input_tokens) + TOTAL(l.output_tokens)
        + TOTAL(l.cache_read_tokens) + TOTAL(l.cache_write_tokens),
    TOTAL(ROUND(l.cost_usd * 1e12))";

/// The uids are a JSON list. The order of the join keeps the planner from
/// reading every row since the start for the few that are left out.
pub(in crate::store) const DIALECT: Dialect = Dialect {
    parameter: '?',
    // Rows from before there were uids have none.
    kept: "(l.uid IS NULL OR l.uid NOT IN (SELECT value FROM json_each(?1)))",
    left_out: "json_each(?1) e CROSS JOIN ledger l WHERE l.uid = e.value",
    sum: |column| format!("TOTAL(l.{column})"),
};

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

impl From<Bound> for Value {
    fn from(value: Bound) -> Value {
        match value {
            Bound::Whole(whole) => Value::from(whole),
            Bound::Text(text) => Value::from(text),
        }
    }
}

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
    ) -> Result<Vec<[f64; 3]>, StoreError> {
        self.sums(of, except, OF_TOTALS, LIMIT_TOTALS).await
    }

    /// The sums of each scope since its start time, of the three columns that
    /// are `days` in the sums and `rows` in the ledger.
    pub(super) async fn sums(
        &self,
        of: Vec<(Scope, i64)>,
        except: Vec<String>,
        days: &'static str,
        rows: &'static str,
    ) -> Result<Vec<[f64; 3]>, StoreError> {
        let uids = serde_json::to_string(&except)?;
        self.run(move |conn| {
            // Every batch sees the same rows, so that order and uids stay true.
            let tx = conn.transaction()?;
            let mut result = Vec::with_capacity(of.len());
            for batch in of.chunks(PAIRS_AT_ONCE) {
                let (sql, values) = statement(&DIALECT, batch, !except.is_empty(), days, rows);
                let values = values.into_iter().map(Value::from);
                let values = std::iter::once(Value::from(uids.clone())).chain(values);
                let mut statement = tx.prepare(&sql)?;
                let parts = statement.query_map(rusqlite::params_from_iter(values), |row| {
                    Ok(Part {
                        sums: [row.get(0)?, row.get(1)?, row.get(2)?],
                        of: row.get(3)?,
                        less: row.get(4)?,
                    })
                })?;
                result.extend(add_up(batch.len(), parts.collect::<Result<_, _>>()?));
            }
            tx.commit()?;
            Ok(result)
        })
        .await
    }

    /// Each row with the start of its step, which is 0 for a report that is
    /// not split. A report that is split has one grouping.
    pub(in crate::store) async fn report(
        &self,
        by: GroupBy,
        then: Option<GroupBy>,
        since: i64,
        of: ReportOf,
        step: Option<Step>,
    ) -> Result<Vec<(i64, ReportRow)>, StoreError> {
        debug_assert!(then.is_none() || step.is_none());
        // Fixed text only: nothing from a caller goes into the statement.
        let (name, key) = grouping(by);
        let (second, second_key, second_order) = match then.map(grouping) {
            Some((name, key)) => (
                format!(", {name} AS then_name"),
                format!(", {key}"),
                ", then_name",
            ),
            None => (String::new(), String::new(), ""),
        };
        let (asked, asked_values) = of.conditions('?', 2);
        let values = std::iter::once(Bound::Whole(since)).chain(asked_values);
        let values: Vec<Bound> = values.collect();
        let (start, split) = match step {
            Some(step) => (step.sql(), format!(", {}", step.sql())),
            None => ("0".to_string(), String::new()),
        };
        let sql = format!(
            "SELECT {name} AS name, {TOTALS}, {PRICING}, {UNREPORTED},
                 {start} AS step{second}
             FROM ledger l
             LEFT JOIN gateway_keys k ON k.id = l.key_id
             LEFT JOIN accounts a ON a.id = l.account_id
             LEFT JOIN projects p ON p.id = k.project_id
             WHERE l.at >= ?1 {asked}
             GROUP BY {key}{second_key}{split}
             ORDER BY name, step{second_order}"
        );
        let sql = match step.is_some() && by.is_unbounded() {
            true => most_used(&sql, ""),
            false => sql,
        };
        let values: Vec<Value> = values.into_iter().map(Value::from).collect();
        self.run(move |conn| {
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
                let count = |column| row.get::<_, i64>(column).map(i64::unsigned_abs);
                let report = ReportRow {
                    group: row.get(0)?,
                    then: then.map(|_| row.get(8)).transpose()?,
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

    pub(in crate::store) async fn use_by_key(
        &self,
        since: i64,
    ) -> Result<Vec<(KeyUse, f64)>, StoreError> {
        let sql = format!(
            "SELECT l.key_id, k.project_id, {TOTALS}, {PRICING}, {UNCOUNTED},
                    TOTAL(ROUND(l.cost_usd * 1e12))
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
                let used = KeyUse {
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
                };
                Ok((used, row.get(10)?))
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
                 cache_write_tokens, cost_usd, billable, uid, provider_request_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                 ?17, ?18)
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
                row.provider_request_id,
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

/// The name of a group and what tells its rows apart, for a grouping.
fn grouping(by: GroupBy) -> (&'static str, &'static str) {
    match by {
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
    }
}
