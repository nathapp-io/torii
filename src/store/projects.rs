//! Projects: every gateway key belongs to one, which may restrict its
//! providers and limit what its keys use together.

use super::keys::{stored_limits, stored_providers};
use super::{Backend, Store, StoreError};
use crate::limits::LimitRule;

/// The project a database starts with, of id 1. It is never renamed or
/// deleted.
pub const DEFAULT_PROJECT: &str = "default";

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: i64,
    pub name: String,
    /// Providers its keys may use; `None` allows all of them.
    pub providers: Option<Vec<String>>,
    pub enabled: bool,
}

/// A new list of providers. `All` lifts the restriction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Providers {
    All,
    Only(Vec<String>),
}

/// A project as a backend holds it, its provider list still text.
pub(super) struct ProjectRow {
    pub id: i64,
    pub name: String,
    pub providers: Result<Option<String>, StoreError>,
    pub enabled: bool,
    pub limits: Result<Option<String>, StoreError>,
    /// How many of its keys are not deleted.
    pub keys: i64,
    /// Milliseconds since 1970, as the store keeps them.
    pub uncounted_since: Option<i64>,
    pub parallel: Option<i64>,
}

/// Exact editable columns, including any malformed JSON an operator
/// may need to repair. Used for a conditional update of the whole form.
#[derive(Debug, Clone)]
pub(crate) struct ProjectSnapshot {
    pub id: i64,
    pub name: String,
    pub providers: Option<String>,
    pub limits: Option<String>,
}

impl Store {
    /// False when the project changed or disappeared after it was read.
    pub(crate) async fn save_project(
        &self,
        old: ProjectSnapshot,
        name: Option<String>,
        providers: Option<Providers>,
        rules: Option<&[LimitRule]>,
    ) -> Result<bool, StoreError> {
        let mut new = old.clone();
        if let Some(name) = name {
            if old.name == DEFAULT_PROJECT && name != old.name {
                return Err(StoreError::DefaultProject);
            }
            new.name = name;
        }
        if let Some(list) = providers {
            new.providers = match list {
                Providers::All => None,
                Providers::Only(only) => stored_providers(Some(&only))?,
            };
        }
        if let Some(rules) = rules {
            new.limits = stored_limits(rules)?;
        }
        match &*self.backend {
            Backend::Sqlite(db) => db.save_project(old, new).await,
            Backend::Postgres(db) => db.save_project(old, new).await,
        }
    }

    /// Creates an enabled project, which carries its restrictions from its
    /// first moment.
    pub async fn create_project(
        &self,
        name: &str,
        providers: Option<&[String]>,
        rules: &[LimitRule],
    ) -> Result<Project, StoreError> {
        let limits = stored_limits(rules)?;
        let list = stored_providers(providers)?;
        let id = match &*self.backend {
            Backend::Sqlite(db) => db.insert_project(name, list, limits).await?,
            Backend::Postgres(db) => db.insert_project(name, list, limits).await?,
        };
        Ok(Project {
            id,
            name: name.to_string(),
            providers: providers.map(<[String]>::to_vec),
            enabled: true,
        })
    }

    /// Changes what is given and leaves the rest. Returns the project's id, as
    /// the other changes of a project do.
    pub async fn edit_project(
        &self,
        name: &str,
        new_name: Option<&str>,
        providers: Option<Providers>,
    ) -> Result<i64, StoreError> {
        if name == DEFAULT_PROJECT && new_name.is_some_and(|new_name| new_name != name) {
            return Err(StoreError::DefaultProject);
        }
        // The outer `None` leaves the stored list, the inner one lifts it.
        let list = match providers {
            None => None,
            Some(Providers::All) => Some(None),
            Some(Providers::Only(only)) => Some(stored_providers(Some(&only))?),
        };
        let found = match &*self.backend {
            Backend::Sqlite(db) => db.update_project(name, new_name, list).await?,
            Backend::Postgres(db) => db.update_project(name, new_name, list).await?,
        };
        existing(found)
    }

    /// Replaces the project's limit rules.
    pub async fn set_project_limits(
        &self,
        name: &str,
        rules: &[LimitRule],
    ) -> Result<i64, StoreError> {
        let list = stored_limits(rules)?;
        let found = match &*self.backend {
            Backend::Sqlite(db) => db.set_project_limits(name, list).await?,
            Backend::Postgres(db) => db.set_project_limits(name, list).await?,
        };
        existing(found)
    }

    pub async fn set_project_enabled(&self, name: &str, enabled: bool) -> Result<i64, StoreError> {
        self.set_project_enabled_if(name, enabled, None).await
    }

    pub(crate) async fn set_project_enabled_if(
        &self,
        name: &str,
        enabled: bool,
        expected: Option<i64>,
    ) -> Result<i64, StoreError> {
        let found = match &*self.backend {
            Backend::Sqlite(db) => db.set_project_enabled(name, enabled, expected).await?,
            Backend::Postgres(db) => db.set_project_enabled(name, enabled, expected).await?,
        };
        existing(found)
    }

    /// Deletes a project that has no keys. Its row stays, under a name that
    /// frees the old one.
    pub async fn delete_project(&self, name: &str) -> Result<i64, StoreError> {
        self.delete_project_if(name, None).await
    }

    pub(crate) async fn delete_project_if(
        &self,
        name: &str,
        expected: Option<i64>,
    ) -> Result<i64, StoreError> {
        if name == DEFAULT_PROJECT {
            return Err(StoreError::DefaultProject);
        }
        match &*self.backend {
            Backend::Sqlite(db) => db.delete_project(name, expected).await,
            Backend::Postgres(db) => db.delete_project(name, expected).await,
        }
    }
}

fn existing(found: Option<i64>) -> Result<i64, StoreError> {
    found.ok_or(StoreError::NoSuchProject)
}

#[cfg(test)]
mod tests;
