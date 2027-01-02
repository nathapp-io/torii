//! Single requests, as the ledger holds them. One that torii refused itself
//! left no row, so it is not among them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::ledger::{Bound, millis};
use super::{Backend, Scope, Store, StoreError};

/// Whose requests are asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RequestOf {
    Key(i64),
    /// Of the keys that are in it now, deleted ones included.
    Project(i64),
    /// Those whose reply came from the account.
    Account(i64),
}

#[derive(Clone, Copy, Debug)]
pub struct RequestFilter {
    /// All of them when `None`.
    pub of: Option<RequestOf>,
    /// Only those with a status of 400 or more, or whose reply did not end.
    pub failed: bool,
    pub since: SystemTime,
    pub last: u32,
}

/// A name for a request that no other one has.
pub fn new_request_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

#[derive(Clone, PartialEq, Debug)]
pub struct RequestRow {
    /// `None` only for a row from before there were ids.
    pub id: Option<String>,
    pub provider_request_id: Option<String>,
    pub at: SystemTime,
    /// The key's label, or `#` and its id when it is not stored any more.
    pub key: String,
    /// The project the key is in now.
    pub project: String,
    pub provider: String,
    pub account: Option<String>,
    pub model: Option<String>,
    pub tag: Option<String>,
    pub status: u16,
    pub latency_ms: u64,
    pub completed: bool,
    /// `None` when the reply told none of its counts.
    pub tokens: Option<u64>,
    pub cost_usd: Option<f64>,
}

/// The columns, in the order of the fields. The counts are not added up here:
/// their sum may be more than the database's integers hold.
const COLUMNS: &str = "l.at,
    CASE WHEN k.deleted THEN k.label || ' (deleted)'
         ELSE COALESCE(k.label, '#' || l.key_id) END,
    CASE WHEN p.deleted THEN p.name || ' (deleted)' ELSE COALESCE(p.name, '-') END,
    l.provider,
    CASE WHEN a.deleted THEN a.name || ' (deleted)'
         ELSE COALESCE(a.name, '#' || l.account_id) END,
    l.model, l.tag, l.status, l.latency_ms, l.completed,
    l.input_tokens, l.output_tokens, l.cache_read_tokens, l.cache_write_tokens,
    l.cost_usd, l.uid, l.provider_request_id";

const TABLES: &str = "ledger l
             LEFT JOIN gateway_keys k ON k.id = l.key_id
             LEFT JOIN accounts a ON a.id = l.account_id
             LEFT JOIN projects p ON p.id = k.project_id";

impl RequestFilter {
    /// The statement and its values, the same for both databases but for the
    /// `mark` before a parameter's number.
    fn sql(&self, mark: char) -> (String, Vec<Bound>) {
        let mut values = vec![millis(self.since), i64::from(self.last)];
        let of = self.of.map_or_else(String::new, |of| {
            let parameter = format!("{mark}3");
            let (condition, id) = match of {
                RequestOf::Key(id) => Scope::Key(id).condition(&parameter),
                RequestOf::Project(id) => Scope::Project(id).condition(&parameter),
                RequestOf::Account(id) => (format!("l.account_id = {parameter}"), id),
            };
            values.push(id);
            format!("AND {condition}")
        });
        let failed = match self.failed {
            true => "AND (l.status >= 400 OR NOT l.completed)",
            false => "",
        };
        let sql = format!(
            "SELECT {COLUMNS}
             FROM {TABLES}
             WHERE l.at >= {mark}1 {of} {failed}
             ORDER BY l.at DESC, l.id DESC
             LIMIT {mark}2"
        );
        (sql, values.into_iter().map(Bound::from).collect())
    }
}

/// The statement for the one request with the id that is bound to it.
fn one(mark: char) -> String {
    format!("SELECT {COLUMNS} FROM {TABLES} WHERE l.uid = {mark}1")
}

/// The time of a row, from the database's milliseconds.
pub(super) fn time(millis: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis.unsigned_abs())
}

/// The sum of the counts that are known.
pub(super) fn sum(counts: [Option<i64>; 4]) -> Option<u64> {
    let known = counts.into_iter().flatten().map(i64::unsigned_abs);
    known.reduce(u64::saturating_add)
}

impl Store {
    /// The newest first. It waits its turn as a report does, as it may have to
    /// look at as many rows.
    pub async fn requests(&self, filter: RequestFilter) -> Result<Vec<RequestRow>, StoreError> {
        self.in_turn(move |backend| async move {
            match &*backend {
                Backend::Sqlite(db) => db.requests(filter.sql('?')).await,
                Backend::Postgres(db) => db.requests(filter.sql('$')).await,
            }
        })
        .await
    }

    /// The request with the id, however old it is.
    pub async fn request(&self, id: String) -> Result<Option<RequestRow>, StoreError> {
        let asked = vec![Bound::Text(id)];
        let found = self.in_turn(move |backend| async move {
            match &*backend {
                Backend::Sqlite(db) => db.requests((one('?'), asked)).await,
                Backend::Postgres(db) => db.requests((one('$'), asked)).await,
            }
        });
        Ok(found.await?.pop())
    }
}

#[cfg(test)]
mod tests;
