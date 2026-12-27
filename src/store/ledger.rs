//! The usage ledger: one row per request. It holds counts and names, never
//! prompt or reply text, and no credential.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Backend, Store, StoreError};
use crate::config::Price;
use crate::usage::Usage;
use crate::wire::Wire;

const TOKENS_PER_PRICE_UNIT: f64 = 1_000_000.0;
/// How long a report waits for the rows just recorded to be stored.
const REPORT_WAIT: Duration = Duration::from_secs(1);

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

/// What one row adds to the totals, by the rules of the SQL `TOTALS`.
#[derive(Clone, Copy)]
pub(super) struct Counted {
    /// Milliseconds since 1970.
    at: i64,
    tokens: u64,
    cost_usd: f64,
    unknown_usage: bool,
}

impl LedgerRow {
    pub(super) fn counted(&self) -> Counted {
        let usage = &self.usage;
        let counts = [
            usage.input,
            usage.output,
            usage.cache_read,
            usage.cache_write,
        ];
        let answered = (200..=299).contains(&self.status) && self.wire != Wire::Opaque;
        Counted {
            at: millis(self.at),
            tokens: counts
                .iter()
                .flatten()
                .map(|&count| integer(count).unsigned_abs())
                .fold(0, u64::saturating_add),
            cost_usd: self.cost_usd.unwrap_or(0.0),
            unknown_usage: answered && counts.iter().all(Option::is_none),
        }
    }
}

impl Totals {
    /// Adds a row that is not read from the database.
    fn add(&mut self, row: Counted) {
        self.requests += 1;
        self.tokens = self.tokens.saturating_add(row.tokens);
        self.cost_usd += row.cost_usd;
        self.unknown_usage += u64::from(row.unknown_usage);
    }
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
    /// Takes a row to be stored soon. Never waits, so it can be called from a
    /// `drop`.
    pub fn record(&self, row: LedgerRow) {
        self.queue.push(row);
    }

    /// Waits until the rows taken so far are stored; false when `within` ran
    /// out.
    pub async fn flush(&self, within: Duration) -> bool {
        self.queue.flush(within).await
    }

    /// How many of the rows taken are not in the database.
    pub(crate) fn unstored_rows(&self) -> u64 {
        self.queue.unstored()
    }

    /// One total for each start time, from one statement and the rows still
    /// waiting to be stored.
    pub async fn totals_for_key(
        &self,
        key_id: i64,
        since: &[SystemTime],
    ) -> Result<Vec<Totals>, StoreError> {
        if since.is_empty() {
            return Ok(Vec::new());
        }
        let since: Vec<i64> = since.iter().copied().map(millis).collect();
        // Copied before the database is read, which leaves these rows out: so
        // each is counted once, whenever it is stored.
        let waiting = self.queue.waiting_for(key_id);
        let except: Vec<String> = waiting.iter().map(|(uid, _)| uid.clone()).collect();
        let mut totals = match &*self.backend {
            Backend::Sqlite(db) => db.totals_for_key(key_id, since.clone(), except).await?,
            Backend::Postgres(db) => db.totals_for_key(key_id, since.clone(), except).await?,
        };
        for (_, row) in waiting {
            for (total, _) in totals.iter_mut().zip(&since).filter(|(_, s)| row.at >= **s) {
                total.add(row);
            }
        }
        Ok(totals)
    }

    /// Totals per group, ordered by group name. A request with no value for the
    /// grouping is in the group `-`.
    pub async fn report(
        &self,
        by: GroupBy,
        since: SystemTime,
    ) -> Result<Vec<ReportRow>, StoreError> {
        // So that a request that has just ended shows. A report of what is
        // stored is still given when that takes too long.
        self.flush(REPORT_WAIT).await;
        match &*self.backend {
            Backend::Sqlite(db) => db.report(by, millis(since)).await,
            Backend::Postgres(db) => db.report(by, millis(since)).await,
        }
    }
}

/// The database's integers are signed: a larger value is stored as the largest.
pub(super) fn integer(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Milliseconds since 1970; an earlier time counts as 1970.
pub(super) fn millis(time: SystemTime) -> i64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests;
