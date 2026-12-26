//! The usage ledger: one row per request. It holds counts and names, never
//! prompt or reply text, and no credential.

use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Row, params};

use super::{Store, StoreError};
use crate::config::Price;
use crate::usage::Usage;
use crate::wire::Wire;

const TOKENS_PER_PRICE_UNIT: f64 = 1_000_000.0;

/// The columns `totals` reads. `TOTAL` is a float that cannot overflow.
const TOTALS: &str = "COUNT(*),
    TOTAL(l.input_tokens) + TOTAL(l.output_tokens)
        + TOTAL(l.cache_read_tokens) + TOTAL(l.cache_write_tokens),
    TOTAL(l.cost_usd),
    COUNT(*) FILTER (WHERE l.status BETWEEN 200 AND 299 AND l.wire <> 'opaque'
        AND COALESCE(l.input_tokens, l.output_tokens,
                     l.cache_read_tokens, l.cache_write_tokens) IS NULL)";

#[derive(Clone, Debug)]
pub struct LedgerRow {
    pub at: SystemTime,
    pub key_id: i64,
    pub tag: Option<String>,
    pub provider: String,
    /// The account whose reply the caller received, if any was.
    pub account_id: Option<i64>,
    pub wire: Wire,
    pub model: Option<String>,
    pub status: u16,
    pub latency_ms: u64,
    pub completed: bool,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
}

#[derive(Default, PartialEq, Debug)]
pub struct Totals {
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    /// Requests answered successfully (2xx, on a wire that reports usage) whose
    /// reply reported none of the four token counts.
    pub unknown_usage: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GroupBy {
    Key,
    Provider,
    Account,
    Model,
    Tag,
}

#[derive(PartialEq, Debug)]
pub struct ReportRow {
    pub group: String,
    pub totals: Totals,
}

/// What the request cost in USD. Unknown when there is no price, or no count at
/// all; a count that is unknown beside known ones adds nothing.
pub fn cost(usage: &Usage, price: Option<&Price>) -> Option<f64> {
    let price = price?;
    let parts = [
        (usage.input, price.input),
        (usage.output, price.output),
        (usage.cache_read, price.cache_read),
        (usage.cache_write, price.cache_write),
    ];
    if parts.iter().all(|(tokens, _)| tokens.is_none()) {
        return None;
    }
    let total: f64 = parts
        .iter()
        .map(|(tokens, price)| tokens.unwrap_or(0) as f64 * price)
        .sum();
    Some(total / TOKENS_PER_PRICE_UNIT)
}

impl Store {
    pub fn record(&self, row: &LedgerRow) -> Result<(), StoreError> {
        self.conn()?.execute(
            "INSERT INTO ledger (at, key_id, tag, provider, account_id, wire, model, status,
                 latency_ms, completed, input_tokens, output_tokens, cache_read_tokens,
                 cache_write_tokens, cost_usd)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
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
            ],
        )?;
        Ok(())
    }

    pub fn totals_for_key(&self, key_id: i64, since: SystemTime) -> Result<Totals, StoreError> {
        let sql = format!("SELECT {TOTALS} FROM ledger l WHERE l.key_id = ?1 AND l.at >= ?2");
        let found = self
            .conn()?
            .query_row(&sql, params![key_id, millis(since)], |row| totals(row, 0))?;
        Ok(found)
    }

    /// Totals per group, ordered by group name. A request with no value for the
    /// grouping is in the group `-`.
    pub fn report(&self, by: GroupBy, since: SystemTime) -> Result<Vec<ReportRow>, StoreError> {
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
        let conn = self.conn()?;
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(params![millis(since)], |row| {
            Ok(ReportRow {
                group: row.get(0)?,
                totals: totals(row, 1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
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

/// SQLite integers are signed: a larger value is stored as the largest.
fn integer(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Milliseconds since 1970; an earlier time counts as 1970.
fn millis(time: SystemTime) -> i64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests;
