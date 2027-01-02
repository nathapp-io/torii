//! The SQL of the usage ledger.

use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Postgres as Db, QueryBuilder, Row};

use super::errors::cancelled;
use super::uncounted::UNCOUNTED;
use super::{Postgres, begin};
use crate::store::days::{Dialect, OF_TOTALS, PAIRS_AT_ONCE, Part, add_up, statement};
use crate::store::ledger::{Bound, integer, millis, most_used};
use crate::store::queue::Queued;
use crate::store::{
    GroupBy, KeyUse, ReportOf, ReportRow, Scope, Step, StoreError, Totals, Uncounted,
};

/// The columns `totals` reads. A sum of `BIGINT` cannot overflow.
pub(in crate::store) const TOTALS: &str = "COUNT(*),
    (COALESCE(SUM(l.input_tokens), 0) + COALESCE(SUM(l.output_tokens), 0)
        + COALESCE(SUM(l.cache_read_tokens), 0)
        + COALESCE(SUM(l.cache_write_tokens), 0))::double precision,
    COALESCE(SUM(l.cost_usd), 0)::double precision";

const LIMIT_TOTALS: &str = "COUNT(*),
    (COALESCE(SUM(l.input_tokens), 0) + COALESCE(SUM(l.output_tokens), 0)
        + COALESCE(SUM(l.cache_read_tokens), 0)
        + COALESCE(SUM(l.cache_write_tokens), 0))::double precision,
    COALESCE(SUM(ROUND((l.cost_usd * 1e12)::numeric)), 0)::double precision";

/// The uids are an array.
pub(in crate::store) const DIALECT: Dialect = Dialect {
    parameter: '$',
    kept: "l.uid NOT IN (SELECT unnest($1::text[]))",
    left_out: "ledger l WHERE l.uid = ANY($1::text[])",
    sum: |column| format!("COALESCE(SUM(l.{column}), 0)::double precision"),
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
const UNREPORTED: &str = "COUNT(*) FILTER (WHERE COALESCE(l.billable,
        l.status BETWEEN 200 AND 299 AND l.wire <> 'opaque')
    AND COALESCE(l.input_tokens, l.output_tokens,
                 l.cache_read_tokens, l.cache_write_tokens) IS NULL)";

impl Postgres {
    /// Stores the rows, all or none, ignoring a uid that is already stored. One
    /// statement, so that a distant server costs one round trip for them all.
    pub(in crate::store) async fn insert_rows(&self, rows: &[Queued]) -> Result<(), StoreError> {
        let rows = rows.to_vec();
        self.run(move |conn| {
            Box::pin(async move {
                insert(&rows).build().execute(conn).await?;
                Ok(())
            })
        })
        .await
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
        self.run(move |conn| {
            Box::pin(async move {
                let mut result = Vec::with_capacity(of.len());
                for batch in of.chunks(PAIRS_AT_ONCE) {
                    let (sql, values) = statement(&DIALECT, batch, !except.is_empty(), days, rows);
                    let query = sqlx::query(AssertSqlSafe(sql)).bind(&except);
                    let query = values
                        .into_iter()
                        .fold(query, |query, value| query.bind(value));
                    let found = query.fetch_all(&mut *conn).await?;
                    let parts = found.iter().map(|row| {
                        Ok(Part {
                            sums: [row.try_get(0)?, row.try_get(1)?, row.try_get(2)?],
                            of: row.try_get::<i32, _>(3)?.into(),
                            less: row.try_get::<i32, _>(4)? == 1,
                        })
                    });
                    let parts = parts.collect::<Result<_, StoreError>>()?;
                    result.extend(add_up(batch.len(), parts));
                }
                Ok(result)
            })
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
                format!(", {name} COLLATE \"C\" AS then_name"),
                format!(", {key}"),
                ", then_name",
            ),
            None => (String::new(), String::new(), ""),
        };
        let (asked, asked_values) = of.conditions('$', 2);
        let values = std::iter::once(Bound::Whole(since)).chain(asked_values);
        let values: Vec<Bound> = values.collect();
        let (start, split) = match step {
            Some(step) => (step.sql(), format!(", {}", step.sql())),
            None => ("0::bigint".to_string(), String::new()),
        };
        let sql = format!(
            "SELECT {name} COLLATE \"C\" AS name, {TOTALS}, {PRICING}, {UNREPORTED},
                 {start} AS step{second}
             FROM ledger l
             LEFT JOIN gateway_keys k ON k.id = l.key_id
             LEFT JOIN accounts a ON a.id = l.account_id
             LEFT JOIN projects p ON p.id = k.project_id
             WHERE l.at >= $1 {asked}
             GROUP BY {key}{second_key}{split}
             ORDER BY name, step{second_order}"
        );
        let sql = match step.is_some() && by.is_unbounded() {
            true => most_used(&sql, "::bigint"),
            false => sql,
        };
        self.read_report(sql, values, |row| {
            let count = |column| row.try_get::<i64, _>(column).map(i64::unsigned_abs);
            let report = ReportRow {
                group: row.try_get(0)?,
                // The column is there only in a report with two groupings.
                then: match row.len() > 8 {
                    true => Some(row.try_get(8)?),
                    false => None,
                },
                totals: totals(row, 1)?,
                counted: count(4)?,
                unpriced: count(5)?,
                unknown_usage: count(6)?,
            };
            Ok((row.try_get(7)?, report))
        })
        .await
    }

    pub(in crate::store) async fn use_by_key(
        &self,
        since: i64,
    ) -> Result<Vec<(KeyUse, f64)>, StoreError> {
        let sql = format!(
            "SELECT l.key_id, k.project_id, {TOTALS}, {PRICING}, {UNCOUNTED},
                    COALESCE(SUM(ROUND((l.cost_usd * 1e12)::numeric)), 0)::double precision
             FROM ledger l
             JOIN gateway_keys k ON k.id = l.key_id
             WHERE l.at >= $1
             GROUP BY l.key_id, k.project_id
             ORDER BY l.key_id"
        );
        self.read_report(sql, vec![since.into()], |row| {
            let count = |column| row.try_get::<i64, _>(column).map(i64::unsigned_abs);
            let used = KeyUse {
                key_id: row.try_get(0)?,
                project_id: row.try_get(1)?,
                totals: totals(row, 2)?,
                counted: count(5)?,
                unpriced: count(6)?,
                uncounted: Uncounted {
                    tokens: count(7)?,
                    cost: count(8)?,
                    unpriced: count(9)?,
                },
            };
            Ok((used, row.try_get(10)?))
        })
        .await
    }

    /// Runs a report's statement, which is given more time than other calls.
    pub(super) async fn read_report<T: Send + 'static>(
        &self,
        sql: String,
        values: Vec<Bound>,
        read: fn(&PgRow) -> Result<T, StoreError>,
    ) -> Result<Vec<T>, StoreError> {
        let limits = self.limits();
        let statement = limits.report.as_millis().to_string();
        // As for other calls, the server gives up on the statement first, and
        // so the connection stays usable.
        let within = limits.report + limits.call.saturating_sub(limits.statement);
        self.run_within(within, StoreError::ReportTimedOut, move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                // For this transaction only: the connection's own limit is
                // back however the transaction ends.
                sqlx::query("SELECT set_config('statement_timeout', $1, true)")
                    .bind(statement)
                    .execute(&mut *tx)
                    .await?;
                let query = sqlx::query(AssertSqlSafe(sql));
                let query = values.into_iter().fold(query, |query, value| match value {
                    Bound::Whole(whole) => query.bind(whole),
                    Bound::Text(text) => query.bind(text),
                });
                let rows = query.fetch_all(&mut *tx).await;
                let rows = rows.map_err(|error| match cancelled(&error) {
                    true => StoreError::ReportTimedOut,
                    false => error.into(),
                })?;
                tx.commit().await?;
                rows.iter().map(read).collect()
            })
        })
        .await
    }
}

/// The one statement that stores all the rows.
fn insert(rows: &[Queued]) -> QueryBuilder<Db> {
    let mut insert = QueryBuilder::<Db>::new(
        "INSERT INTO ledger (at, key_id, tag, provider, account_id, wire, model, status,
             latency_ms, completed, input_tokens, output_tokens, cache_read_tokens,
             cache_write_tokens, cost_usd, billable, uid, provider_request_id) ",
    );
    insert.push_values(rows, |mut values, Queued { uid, row }| {
        values
            .push_bind(millis(row.at))
            .push_bind(row.key_id)
            .push_bind(row.tag.as_deref())
            .push_bind(row.provider.as_str())
            .push_bind(row.account_id)
            .push_bind(row.wire.name())
            .push_bind(row.model.as_deref())
            .push_bind(i32::from(row.status))
            .push_bind(integer(row.latency_ms))
            .push_bind(row.completed)
            .push_bind(row.usage.input.map(integer))
            .push_bind(row.usage.output.map(integer))
            .push_bind(row.usage.cache_read.map(integer))
            .push_bind(row.usage.cache_write.map(integer))
            .push_bind(row.cost_usd)
            .push_bind(row.billable)
            .push_bind(uid.as_str())
            .push_bind(row.provider_request_id.as_deref());
    });
    insert.push(" ON CONFLICT (uid) DO NOTHING");
    insert
}

/// Reads the `TOTALS` columns, the first of them at `start`.
fn totals(row: &PgRow, start: usize) -> Result<Totals, StoreError> {
    let count = |column| row.try_get::<i64, _>(column).map(i64::unsigned_abs);
    Ok(Totals {
        requests: count(start)?,
        tokens: row.try_get::<f64, _>(start + 1)? as u64,
        cost_usd: row.try_get(start + 2)?,
    })
}

/// The name of a group and what tells its rows apart, for a grouping.
fn grouping(by: GroupBy) -> (&'static str, &'static str) {
    match by {
        GroupBy::Key => (
            "CASE WHEN k.deleted THEN k.label || ' (deleted)'
                 ELSE COALESCE(k.label, '#' || l.key_id) END",
            "l.key_id, k.label, k.deleted",
        ),
        GroupBy::Provider => ("l.provider", "l.provider"),
        GroupBy::Account => (
            "CASE WHEN a.deleted THEN a.provider || '/' || a.name || ' (deleted)'
                 ELSE COALESCE(a.provider || '/' || a.name, '#' || l.account_id, '-') END",
            "l.account_id, a.provider, a.name, a.deleted",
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
