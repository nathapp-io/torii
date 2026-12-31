//! A key's or a project's own cap on requests under way. Setting one keeps
//! versions out that would ignore it.

use super::{Backend, Store, StoreError};

impl Store {
    /// `None` goes back to the config's cap. Returns false when there is no
    /// such key, or it is deleted.
    pub async fn set_key_parallel(&self, id: i64, cap: Option<u32>) -> Result<bool, StoreError> {
        let cap = cap.map(i64::from);
        match &*self.backend {
            Backend::Sqlite(db) => db.set_key_parallel(id, cap).await,
            Backend::Postgres(db) => db.set_key_parallel(id, cap).await,
        }
    }

    /// As `set_key_parallel`. Returns the project's id, or
    /// `StoreError::NoSuchProject`.
    pub async fn set_project_parallel(
        &self,
        name: &str,
        cap: Option<u32>,
    ) -> Result<i64, StoreError> {
        let cap = cap.map(i64::from);
        let found = match &*self.backend {
            Backend::Sqlite(db) => db.set_project_parallel(name, cap).await?,
            Backend::Postgres(db) => db.set_project_parallel(name, cap).await?,
        };
        found.ok_or(StoreError::NoSuchProject)
    }
}
