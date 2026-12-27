//! The check value: a known text sealed with the master key, by which a later
//! start learns whether it holds the same key. It is kept as base64 text.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::{Backend, Store, StoreError};

/// Its name in `meta`.
pub(super) const NAME: &str = "master_check";

/// Whether there are accounts and no check value. A start stores one unless its
/// key opens none of the accounts, so the key is then not known to be theirs.
pub(super) const KEY_UNKNOWN: &str = "SELECT EXISTS (SELECT 1 FROM accounts)
    AND NOT EXISTS (SELECT 1 FROM meta WHERE name = 'master_check')";

impl Store {
    pub async fn master_check(&self) -> Result<Option<Vec<u8>>, StoreError> {
        let stored = match &*self.backend {
            Backend::Sqlite(db) => db.master_check().await?,
            Backend::Postgres(db) => db.master_check().await?,
        };
        Ok(stored.map(decoded))
    }

    /// Stores `sealed` unless there is one already, and returns the one that is stored.
    pub async fn keep_master_check(&self, sealed: &[u8]) -> Result<Vec<u8>, StoreError> {
        let text = STANDARD.encode(sealed);
        let stored = match &*self.backend {
            Backend::Sqlite(db) => db.keep_master_check(text).await?,
            Backend::Postgres(db) => db.keep_master_check(text).await?,
        };
        Ok(decoded(stored))
    }

    /// Replaces the check value if there are no accounts when it is written.
    /// Used on SQLite only: on PostgreSQL another instance may be using the
    /// database, so a stored value stays.
    pub async fn replace_master_check(&self, sealed: &[u8]) -> Result<(), StoreError> {
        let text = STANDARD.encode(sealed);
        match &*self.backend {
            Backend::Sqlite(db) => db.replace_master_check(text).await,
            Backend::Postgres(db) => db.replace_master_check(text).await,
        }
    }
}

/// A value that is not base64 reads as empty: too short to be sealed data, so
/// it is taken as damaged.
fn decoded(text: String) -> Vec<u8> {
    STANDARD.decode(text).unwrap_or_default()
}
