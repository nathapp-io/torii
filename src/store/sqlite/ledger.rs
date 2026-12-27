//! The SQL of the usage ledger.

use std::time::Duration;

use rusqlite::types::Value;
use rusqlite::{Connection, Row, TransactionBehavior, params};

use super::{BUSY_WAIT, Sqlite};
use crate::store::ledger::{integer, millis};
use crate::store::queue::Queued;
use crate::store::{GroupBy, ReportRow, StoreError, Totals};

/// The columns `totals` reads. `TOTAL` is a float that cannot overflow.
pub(in crate::store) const TOTALS: &str = "COUNT(*),
    TOTAL(l.input_tokens) + TOTAL(l.output_tokens)
        + TOTAL(l.cache_read_tokens) + TOTAL(l.cache_write_tokens),
    TOTAL(l.cost_usd),
    COUNT(*) FILTER (WHERE l.status BETWEEN 200 AND 299 AND l.wire <> 'opaque'
        AND COALESCE(l.input_tokens, l.output_tokens,
                     l.cache_read_tokens, l.cache_write_tokens) IS NULL)";

impl Sqlite {
    /// Stores the rows, all or none, ignoring a uid that is already stored. It
    /// does not wait for another's lock: the connection is shared, and every
    /// other call would wait with it.
    pub(in crate::store) async fn insert_rows(&self, rows: &[Queued]) -> Result<(), StoreError> {
        let rows = rows.to_vec();
        self.run(move |conn| {
            conn.busy_timeout(Duration::ZERO)?;
            let inserted = insert(conn, &rows);
            conn.busy_timeout(BUSY_WAIT)?;
            inserted
        })
        .await
    }

    /// `since` holds at least one time, in milliseconds. `except` lists the
    /// uids to leave out.
    pub(in crate::store) async fn totals_for_key(
        &self,
        key_id: i64,
        since: Vec<i64>,
        except: Vec<String>,
    ) -> Result<Vec<Totals>, StoreError> {
        let except = serde_json::to_string(&except)?;
        self.run(move |conn| {
            // One select for each start, numbered to keep their order.
            let selects: Vec<String> = (0..since.len())
                .map(|n| {
                    let start = n + 3;
                    // Rows from before there were uids have none.
                    format!(
                        "SELECT {n} AS n, {TOTALS} FROM ledger l
                         WHERE l.key_id = ?1 AND l.at >= ?{start}
                             AND (l.uid IS NULL
                                 OR l.uid NOT IN (SELECT value FROM json_each(?2)))"
                    )
                })
                .collect();
            let sql = format!("{} ORDER BY n", selects.join(" UNION ALL "));
            let values = [Value::from(key_id), Value::from(except)]
                .into_iter()
                .chain(since.into_iter().map(Value::from));
            let mut statement = conn.prepare(&sql)?;
            let rows =
                statement.query_map(rusqlite::params_from_iter(values), |row| totals(row, 1))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(in crate::store) async fn report(
        &self,
        by: GroupBy,
        since: i64,
    ) -> Result<Vec<ReportRow>, StoreError> {
        // Fixed text only: nothing from a caller goes into the statement.
        let (name, key) = match by {
            GroupBy::Key => ("COALESCE(k.label, '#' || l.key_id)", "l.key_id"),
            GroupBy::Provider => ("l.provider", "l.provider"),
            GroupBy::Account => (
                "COALESCE(a.provider || '/' || a.name, '#' || l.account_id, '-')",
                "l.account_id",
            ),
            GroupBy::Model => ("COALESCE(l.model, '-')", "l.model"),
            GroupBy::Tag => ("COALESCE(l.tag, '-')", "l.tag"),
        };
        let sql = format!(
            "SELECT {name} AS name, {TOTALS}
             FROM ledger l
             LEFT JOIN gateway_keys k ON k.id = l.key_id
             LEFT JOIN accounts a ON a.id = l.account_id
             WHERE l.at >= ?1
             GROUP BY {key}
             ORDER BY name"
        );
        self.run(move |conn| {
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(params![since], |row| {
                Ok(ReportRow {
                    group: row.get(0)?,
                    totals: totals(row, 1)?,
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
                 cache_write_tokens, cost_usd, uid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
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
        unknown_usage: count(start + 3)?,
    })
}
