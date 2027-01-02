//! What the operator lists. A stored list that cannot be read is an error of
//! its own field and hides nothing else, so that it can be set anew.

use std::collections::HashMap;
use std::time::SystemTime;

use super::keys::{cap, read_limits, read_providers};
use super::uncounted::time;
use super::{Backend, Store, StoreError};
use crate::limits::LimitRule;

/// A key that is not deleted.
#[derive(Debug)]
pub struct ListedKey {
    pub(crate) snapshot: Option<super::KeySnapshot>,
    pub id: i64,
    pub label: String,
    pub project: String,
    pub providers: Result<Option<Vec<String>>, StoreError>,
    pub limits: Result<Vec<LimitRule>, StoreError>,
    pub enabled: bool,
    /// As `FoundKey::uncounted_since`.
    pub uncounted_since: Option<SystemTime>,
    /// `None` for a key from before this was kept.
    pub created_at: Option<SystemTime>,
    /// As `FoundKey::expires_at`.
    pub expires_at: Option<SystemTime>,
    /// As `FoundKey::parallel`.
    pub parallel: Option<u32>,
}

/// A project that is not deleted.
#[derive(Debug)]
pub struct ListedProject {
    pub(crate) snapshot: Option<super::ProjectSnapshot>,
    pub id: i64,
    pub name: String,
    pub providers: Result<Option<Vec<String>>, StoreError>,
    pub limits: Result<Vec<LimitRule>, StoreError>,
    pub enabled: bool,
    /// How many of its keys are not deleted.
    pub keys: u64,
    /// As `FoundKey::uncounted_since`.
    pub uncounted_since: Option<SystemTime>,
    /// As `FoundKey::parallel`.
    pub parallel: Option<u32>,
}

impl Store {
    /// The keys, by id.
    pub async fn key_listing(&self) -> Result<Vec<ListedKey>, StoreError> {
        let rows = match &*self.backend {
            Backend::Sqlite(db) => db.keys().await?,
            Backend::Postgres(db) => db.keys().await?,
        };
        let listed = rows.into_iter().map(|row| ListedKey {
            snapshot: match (&row.providers, &row.limits) {
                (Ok(providers), Ok(limits)) => Some(super::KeySnapshot {
                    id: row.id,
                    label: row.label.clone(),
                    project_id: row.project_id,
                    providers: providers.clone(),
                    limits: limits.clone(),
                    expires_at: row.expires_at,
                }),
                _ => None,
            },
            id: row.id,
            label: row.label,
            project: row.project,
            providers: row.providers.and_then(read_providers),
            limits: row.limits.and_then(read_limits),
            enabled: row.enabled,
            uncounted_since: row.uncounted_since.map(time),
            created_at: row.created_at.map(time),
            expires_at: row.expires_at.map(time),
            parallel: row.parallel.map(cap),
        });
        Ok(listed.collect())
    }

    /// When the last request of each key that is not deleted came that is in the
    /// usage reports, also while its row waits to be stored. One that no account
    /// could answer is such a request, a refused one is not.
    pub async fn last_used(&self) -> Result<HashMap<i64, SystemTime>, StoreError> {
        // Copied first: a row that is stored meanwhile is then seen twice, not
        // missed.
        let waiting = self.queue.waiting_rows();
        let rows = match &*self.backend {
            Backend::Sqlite(db) => db.last_used().await?,
            Backend::Postgres(db) => db.last_used().await?,
        };
        let mut used: HashMap<i64, Option<i64>> = rows.into_iter().collect();
        for (_, row) in waiting {
            if let Some(last) = used.get_mut(&row.key_id) {
                *last = (*last).max(Some(row.at));
            }
        }
        let known = used
            .into_iter()
            .filter_map(|(id, at)| Some((id, time(at?))));
        Ok(known.collect())
    }

    /// The projects, by name.
    pub async fn project_listing(&self) -> Result<Vec<ListedProject>, StoreError> {
        let rows = match &*self.backend {
            Backend::Sqlite(db) => db.projects().await?,
            Backend::Postgres(db) => db.projects().await?,
        };
        let listed = rows.into_iter().map(|row| ListedProject {
            snapshot: match (&row.providers, &row.limits) {
                (Ok(providers), Ok(limits)) => Some(super::ProjectSnapshot {
                    id: row.id,
                    name: row.name.clone(),
                    providers: providers.clone(),
                    limits: limits.clone(),
                }),
                _ => None,
            },
            id: row.id,
            name: row.name,
            providers: row.providers.and_then(read_providers),
            limits: row.limits.and_then(read_limits),
            enabled: row.enabled,
            keys: row.keys.unsigned_abs(),
            uncounted_since: row.uncounted_since.map(time),
            parallel: row.parallel.map(cap),
        });
        Ok(listed.collect())
    }
}
