//! The usage ledger: one row per request. It holds counts and names, never
//! prompt or reply text, and no credential.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::reports::MOST_GROUPS;
use super::uncounted::Uncounted;
use super::{Backend, Store, StoreError, new_request_id};
use crate::config::Price;
use crate::usage::Usage;
use crate::wire::Wire;

mod prune;

const TOKENS_PER_PRICE_UNIT: f64 = 1_000_000.0;

#[derive(Clone, Debug)]
pub struct LedgerRow {
    pub at: SystemTime,
    pub key_id: i64,
    /// The project at arrival. Limits always follow current membership.
    pub project_id: i64,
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
    /// Whether the provider may bill for this request: a `POST` that costs
    /// something, sent to an account, answered with success or left by the
    /// caller before a reply. A billable row that reports no use is a request
    /// whose use is unknown, not one that cost nothing.
    pub billable: bool,
    /// What the provider calls the request, for a question to its support.
    pub provider_request_id: Option<String>,
}

#[derive(Default, PartialEq, Debug)]
pub struct Totals {
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// Whose requests a total counts.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Scope {
    Key(i64),
    Project(i64),
}

impl Scope {
    /// Whether a row of this key, in this project, is one of the scope's.
    pub(super) fn holds(self, key_id: i64, project_id: i64) -> bool {
        match self {
            Scope::Key(id) => key_id == id,
            Scope::Project(id) => project_id == id,
        }
    }

    /// The condition on the ledger that picks this scope's rows, written
    /// around `parameter`, and the id to bind to it.
    pub(super) fn condition(self, parameter: &str) -> (String, i64) {
        match self {
            Scope::Key(id) => (format!("l.key_id = {parameter}"), id),
            // The keys that are in it now, deleted ones included.
            Scope::Project(id) => {
                let keys = format!("SELECT id FROM gateway_keys WHERE project_id = {parameter}");
                (format!("l.key_id IN ({keys})"), id)
            }
        }
    }
}

/// What one row adds to the totals, by the rules of the SQL `TOTALS`, and whose
/// totals it adds to.
#[derive(Clone, Copy)]
pub(super) struct Counted {
    /// Read by `uncounted` too, which counts a row that waits for the project
    /// its key is in now, not the one the row names.
    pub(super) key_id: i64,
    project_id: Option<i64>,
    /// Milliseconds since 1970. Read by `uncounted` too, which counts a row
    /// that waits only from the time it asks for.
    pub(super) at: i64,
    tokens: u64,
    cost_usd: f64,
    /// Whether the provider may bill for the row, and whether it reported any
    /// token count and any cost: a billable row that reports none of them is
    /// uncounted toward it.
    billable: bool,
    reports_tokens: bool,
    reports_cost: bool,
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
        Counted {
            key_id: self.key_id,
            project_id: Some(self.project_id),
            at: millis(self.at),
            tokens: counts
                .iter()
                .flatten()
                .map(|&count| integer(count).unsigned_abs())
                .fold(0, u64::saturating_add),
            cost_usd: self.cost_usd.unwrap_or(0.0),
            billable: self.billable,
            reports_tokens: counts.iter().any(Option::is_some),
            reports_cost: self.cost_usd.is_some(),
        }
    }
}

impl Counted {
    pub(super) fn is_in(&self, scope: Scope) -> bool {
        match scope {
            Scope::Key(id) => self.key_id == id,
            Scope::Project(id) => self.project_id == Some(id),
        }
    }

    /// What the row adds to the numbers of uncounted requests, by the rules of
    /// the SQL `UNCOUNTED`.
    pub(super) fn uncounted(&self) -> Uncounted {
        Uncounted {
            tokens: u64::from(self.billable && !self.reports_tokens),
            cost: u64::from(self.billable && !self.reports_cost),
            unpriced: u64::from(self.billable && !self.reports_cost && self.reports_tokens),
        }
    }
}

const PICOS: f64 = 1e12;

impl Totals {
    pub(crate) fn usd_from_picos(picos: f64) -> f64 {
        picos / PICOS
    }

    /// From the sums of the columns of `LIMIT_TOTALS`.
    pub(super) fn of([requests, tokens, cost_picos]: [f64; 3]) -> Totals {
        Totals {
            requests: requests as u64,
            tokens: tokens as u64,
            cost_usd: Self::usd_from_picos(cost_picos),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GroupBy {
    Key,
    Provider,
    Account,
    Model,
    Tag,
    /// The project each key is in now; deleted keys count too.
    Project,
}

/// Which requests a report counts: all of them, but for what a field asks for.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct ReportOf {
    pub key: Option<i64>,
    /// Of the keys that are in it now, deleted ones included.
    pub project: Option<i64>,
    /// Those whose reply came from the account.
    pub account: Option<i64>,
    pub provider: Option<String>,
    /// `-` for the requests that name none.
    pub model: Option<String>,
    /// Without those of keys that are deleted, or not stored any more.
    pub live_keys: bool,
}

/// A value that a statement is given apart from its text.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Bound {
    Whole(i64),
    Text(String),
}

impl From<i64> for Bound {
    fn from(whole: i64) -> Bound {
        Bound::Whole(whole)
    }
}

/// The model that stands for the requests without one, as a report names them.
const NO_MODEL: &str = "-";

impl ReportOf {
    /// The conditions on the ledger, each after an `AND`, and their values,
    /// which are numbered from `first` on after `mark`. What was asked for is
    /// among the values only, never in the text.
    pub(super) fn conditions(&self, mark: char, first: usize) -> (String, Vec<Bound>) {
        let mut values = Vec::new();
        let mut parameter = |value: Bound| {
            values.push(value);
            format!("{mark}{}", first + values.len() - 1)
        };
        let mut conditions = Vec::new();
        if let Some(id) = self.key {
            conditions.push(Scope::Key(id).condition(&parameter(id.into())).0);
        }
        if let Some(id) = self.project {
            conditions.push(Scope::Project(id).condition(&parameter(id.into())).0);
        }
        if let Some(id) = self.account {
            conditions.push(format!("l.account_id = {}", parameter(id.into())));
        }
        if let Some(provider) = &self.provider {
            let provider = parameter(Bound::Text(provider.clone()));
            conditions.push(format!("l.provider = {provider}"));
        }
        match self.model.as_deref() {
            Some(NO_MODEL) => conditions.push("l.model IS NULL".to_string()),
            Some(model) => {
                let model = parameter(Bound::Text(model.to_string()));
                conditions.push(format!("l.model = {model}"));
            }
            None => {}
        }
        if self.live_keys {
            // Not true either of a key that has no row.
            conditions.push("NOT k.deleted".to_string());
        }
        let text = conditions.iter().map(|one| format!("AND {one} "));
        (text.collect(), values)
    }
}

#[derive(PartialEq, Debug)]
pub struct ReportRow {
    pub group: String,
    /// The group of the second grouping, in a report that has one.
    pub then: Option<String>,
    pub totals: Totals,
    /// Requests with at least one of the four token counts.
    pub counted: u64,
    /// Those of them with no cost.
    pub unpriced: u64,
    /// Requests that the provider may bill for and that reported none of the
    /// four token counts: those that `uncounted` counts toward tokens. A row
    /// from before there was a mark for that counts when its reply was a 2xx on
    /// a wire that reports usage.
    pub unknown_usage: u64,
}

impl GroupBy {
    /// Whether there may be any number of groups, as the operator makes none of
    /// them.
    pub(super) fn is_unbounded(self) -> bool {
        matches!(self, GroupBy::Tag | GroupBy::Model)
    }
}

/// The statement of a history whose groups `used` names, a whole statement, with
/// all but the most used of them summed up under an empty name. The ledger is
/// read once. `whole` has a sum of counts be a whole number again.
pub(super) fn most_used(used: &str, whole: &str) -> String {
    format!(
        "WITH used (name, requests, tokens, cost, counted, unpriced, unreported, step)
              AS MATERIALIZED ({used}),
          top AS (SELECT name FROM used GROUP BY name
                  ORDER BY SUM(requests) DESC, name LIMIT {MOST_GROUPS}),
          named AS (SELECT CASE WHEN name IN (SELECT name FROM top) THEN name ELSE '' END
                        AS own, used.* FROM used)
         SELECT own, SUM(requests){whole}, SUM(tokens), SUM(cost), SUM(counted){whole},
             SUM(unpriced){whole}, SUM(unreported){whole}, step
         FROM named GROUP BY own, step ORDER BY own, step"
    )
}

/// The length of time that a history is split by. In UTC, as limits count.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Hour,
    Day,
}

impl Step {
    pub fn length(self) -> Duration {
        Duration::from_secs(match self {
            Step::Hour => 3600,
            Step::Day => 86_400,
        })
    }

    /// The start, in milliseconds, of the step that a ledger row `l` is in.
    /// Days since 1970 start at midnight, so a whole division finds it.
    pub(super) fn sql(self) -> String {
        let length = self.length().as_millis();
        format!("l.at / {length} * {length}")
    }
}

/// What one group used in one step of a history.
#[derive(PartialEq, Debug)]
pub struct StepRow {
    pub start: SystemTime,
    pub row: ReportRow,
}

/// What one key has used.
#[derive(PartialEq, Debug)]
pub struct KeyUse {
    pub key_id: i64,
    /// The project it is in now.
    pub project_id: i64,
    pub totals: Totals,
    /// As in `ReportRow`.
    pub counted: u64,
    pub unpriced: u64,
    /// Its requests that may be billed and could not be counted.
    pub uncounted: Uncounted,
}

/// What the request cost in USD: what was billed, where the reply says so, else
/// the tokens at `price`. Unknown when there is no price, or no count at all; a
/// count that is unknown beside known ones adds nothing.
pub fn cost(usage: &Usage, price: Option<&Price>) -> Option<f64> {
    if usage.billed.is_some() {
        return usage.billed;
    }
    let price = price?;
    let counts = [
        usage.input,
        usage.output,
        usage.cache_read,
        usage.cache_write,
    ];
    if counts.iter().all(Option::is_none) {
        return None;
    }
    let [input, output, cache_read, cache_write] = counts.map(|count| count.unwrap_or(0));
    let prompt = input.saturating_add(cache_read).saturating_add(cache_write);
    let rates = price.rates(prompt);
    let parts = [
        (input, rates.input),
        (output, rates.output),
        (cache_read, rates.cache_read),
        (cache_write, rates.cache_write),
    ];
    let total: f64 = parts
        .iter()
        .map(|(tokens, rate)| *tokens as f64 * rate)
        .sum();
    Some(total / TOKENS_PER_PRICE_UNIT)
}

impl Store {
    /// Takes a row to be stored soon. Never waits, so it can be called from a
    /// `drop`.
    pub fn record(&self, row: LedgerRow) {
        self.record_as(new_request_id(), row);
    }

    /// `record` under an id that the caller was told.
    pub(crate) fn record_as(&self, id: String, row: LedgerRow) {
        self.queue.push(id, row);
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

    /// Snapshot pending rows before reading totals. Excluding their UIDs
    /// from SQL counts each once even if the writer commits in between.
    /// Like persisted rows, these follow a key when it moves projects.
    ///
    /// For a project the keys that wait are looked up first, and then only the
    /// rows that are asked for are copied: the queue is long just when the
    /// database is slow. A key whose first row came in between counts for
    /// the project its request came for, for this one check.
    pub(super) async fn pending_usage(
        &self,
        scopes: &[Scope],
    ) -> Result<Vec<(String, Counted)>, StoreError> {
        if !scopes.iter().any(|s| matches!(s, Scope::Project(_))) {
            return Ok(self.queue.waiting_for(scopes));
        }
        let keys = self.queue.waiting_keys();
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let projects = self.key_projects(&keys).await?;
        Ok(self.queue.waiting_in(|row| {
            if keys.binary_search(&row.key_id).is_ok() {
                row.project_id = projects.get(&row.key_id).copied();
            }
            scopes.iter().any(|&scope| row.is_in(scope))
        }))
    }

    /// One total for each pair, from one statement and the rows still queued.
    pub async fn totals(&self, of: &[(Scope, SystemTime)]) -> Result<Vec<Totals>, StoreError> {
        if of.is_empty() {
            return Ok(Vec::new());
        }
        let scopes: Vec<Scope> = of.iter().map(|&(scope, _)| scope).collect();
        let of: Vec<(Scope, i64)> = of
            .iter()
            .map(|&(scope, since)| (scope, millis(since)))
            .collect();
        let waiting = self.pending_usage(&scopes).await?;
        let except: Vec<String> = waiting.iter().map(|(uid, _)| uid.clone()).collect();
        let sums = match &*self.backend {
            Backend::Sqlite(db) => db.totals(of.clone(), except).await?,
            Backend::Postgres(db) => db.totals(of.clone(), except).await?,
        };
        // Apply the same per-charge rounding as the ledger triggers.
        let mut totals = Vec::with_capacity(of.len());
        for (mut sums, &(scope, since)) in sums.into_iter().zip(&of) {
            let mut pending = 0.0;
            let mut requests = 0;
            let mut tokens = 0_u64;
            for &(_, row) in &waiting {
                if row.is_in(scope) && row.at >= since {
                    requests += 1;
                    tokens = tokens.saturating_add(row.tokens);
                    pending += (row.cost_usd * PICOS).round();
                }
            }
            sums[2] += pending;
            let mut total = Totals::of(sums);
            total.requests += requests;
            total.tokens = total.tokens.saturating_add(tokens);
            totals.push(total);
        }
        Ok(totals)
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
