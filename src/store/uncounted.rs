//! The setting that stops a key's requests when one of them is not counted.
//! It is the time from which such a request stops the key; no time allows them
//! all. Nothing of its own says that a key is stopped: it follows from the
//! ledger, the setting and the time, as a reached limit does. Here too is how
//! many requests of a scope are uncounted, which is what the setting is read
//! against.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::ledger::{Counted, millis};
use super::{Backend, Scope, Store, StoreError};

/// How many requests are uncounted: those that may be billed and report no
/// token count, and those that have no cost.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Uncounted {
    pub tokens: u64,
    pub cost: u64,
    /// Those of `cost` that did report tokens: their model had no price.
    pub unpriced: u64,
}

impl Uncounted {
    /// From the sums of the columns of `UNCOUNTED`.
    pub(super) fn of(sums: [f64; 3]) -> Uncounted {
        let [tokens, cost, unpriced] = sums.map(|sum| sum as u64);
        Uncounted {
            tokens,
            cost,
            unpriced,
        }
    }

    /// Adds the numbers of `row`, or of many rows, to these.
    pub(crate) fn add(&mut self, row: Uncounted) {
        self.tokens = self.tokens.saturating_add(row.tokens);
        self.cost = self.cost.saturating_add(row.cost);
        self.unpriced = self.unpriced.saturating_add(row.unpriced);
    }
}

impl Store {
    /// Sets the time from which a request of the key that is not counted stops
    /// it; `None` allows them all. Returns false when there is no such key, or
    /// it is deleted.
    pub async fn set_key_uncounted(
        &self,
        id: i64,
        since: Option<SystemTime>,
    ) -> Result<bool, StoreError> {
        let since = since.map(millis);
        match &*self.backend {
            Backend::Sqlite(db) => db.set_key_uncounted(id, since).await,
            Backend::Postgres(db) => db.set_key_uncounted(id, since).await,
        }
    }

    /// Sets the time from which a request of a key in the project that is not
    /// counted stops the keys that are in it now. Returns the project's id, or
    /// `StoreError::NoSuchProject`.
    pub async fn set_project_uncounted(
        &self,
        name: &str,
        since: Option<SystemTime>,
    ) -> Result<i64, StoreError> {
        let since = since.map(millis);
        let found = match &*self.backend {
            Backend::Sqlite(db) => db.set_project_uncounted(name, since).await?,
            Backend::Postgres(db) => db.set_project_uncounted(name, since).await?,
        };
        found.ok_or(StoreError::NoSuchProject)
    }

    /// One result for each pair, in its order: how many requests at or after
    /// that time are uncounted toward tokens, and how many toward cost. As
    /// `totals`, the rows that still wait are counted, and none is counted
    /// twice; a row that waits counts for the project its key is in now, so a
    /// key that is moved takes it along as it takes the stored ones.
    pub async fn uncounted(
        &self,
        of: &[(Scope, SystemTime)],
    ) -> Result<Vec<Uncounted>, StoreError> {
        if of.is_empty() {
            return Ok(Vec::new());
        }
        let of: Vec<(Scope, i64)> = of
            .iter()
            .map(|&(scope, since)| (scope, millis(since)))
            .collect();
        // Copied before the database is read, which leaves these rows out of
        // its numbers: so each is counted once, whenever it is stored. The
        // project of a row that waits is the one its key is in now, so that a
        // key that is moved takes it along, as it takes the stored ones.
        let waiting = self.queue.waiting_rows();
        let projects = match of
            .iter()
            .any(|&(scope, _)| matches!(scope, Scope::Project(_)))
        {
            true => self.projects_of(&waiting).await?,
            false => HashMap::new(),
        };
        let in_scope = |row: &Counted, scope: Scope| {
            let project = projects.get(&row.key_id).copied();
            holds(scope, row.key_id, project)
        };
        let waiting: Vec<(String, Counted)> = waiting
            .into_iter()
            .filter(|(_, row)| of.iter().any(|&(scope, _)| in_scope(row, scope)))
            .collect();
        let except: Vec<String> = waiting.iter().map(|(uid, _)| uid.clone()).collect();
        let mut counts = match &*self.backend {
            Backend::Sqlite(db) => db.uncounted(of.clone(), except).await?,
            Backend::Postgres(db) => db.uncounted(of.clone(), except).await?,
        };
        for (_, row) in waiting {
            for (count, &(scope, since)) in counts.iter_mut().zip(&of) {
                if row.at >= since && in_scope(&row, scope) {
                    count.add(row.uncounted());
                }
            }
        }
        Ok(counts)
    }

    /// The project each of the keys with a row that waits is in now.
    async fn projects_of(
        &self,
        waiting: &[(String, Counted)],
    ) -> Result<HashMap<i64, i64>, StoreError> {
        let mut keys: Vec<i64> = waiting.iter().map(|(_, row)| row.key_id).collect();
        keys.sort_unstable();
        keys.dedup();
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        self.key_projects(&keys).await
    }
}

/// Whether a row of `key_id`, whose key is in `project` now, is one of the
/// scope's. A key that is in no project is in none of the project scopes.
fn holds(scope: Scope, key_id: i64, project: Option<i64>) -> bool {
    match scope {
        Scope::Key(id) => id == key_id,
        Scope::Project(id) => project == Some(id),
    }
}

/// The time a stored number of milliseconds stands for; one from before 1970
/// counts as 1970, as it does when it is stored.
pub(super) fn time(millis: i64) -> SystemTime {
    let millis = u64::try_from(millis).unwrap_or(0);
    UNIX_EPOCH + Duration::from_millis(millis)
}

#[cfg(test)]
mod tests;
