//! The check value: a known text sealed with the master key, by which a later
//! start learns whether it holds the same key. It is kept as base64 text.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::{Backend, Store, StoreError};

/// Its name in `meta`.
pub(super) const NAME: &str = "master_check";
/// That of the check value a rotation has replaced, by which the key from before
/// it is known.
pub(super) const BEFORE: &str = "master_check_before";

pub(super) const HAS_ACCOUNTS: &str =
    "SELECT EXISTS (SELECT 1 FROM accounts WHERE deleted = FALSE)";

/// What an account's secret is written under.
pub(super) enum Under {
    /// The check value, as kept, that the key of a running gateway opened at
    /// its start.
    Check(Option<String>),
    /// Nothing, for the tests inside the library: no other build has it, so
    /// every other write is compared.
    #[cfg(test)]
    Unchecked,
}

impl Under {
    pub(super) fn new(check: Option<&[u8]>) -> Under {
        Under::Check(check.map(|sealed| STANDARD.encode(sealed)))
    }

    /// Refuses the write unless the key is still the database's. `stored` and
    /// `has_accounts` are read in the transaction that writes.
    ///
    /// A start stores a check value unless its key opens none of the accounts,
    /// so where there was none and there are accounts, the key is not known to
    /// be theirs.
    pub(super) fn allow(
        &self,
        stored: Option<String>,
        has_accounts: bool,
    ) -> Result<(), StoreError> {
        match self {
            Under::Check(known) if stored != *known => Err(StoreError::MasterKeyChanged),
            Under::Check(None) if has_accounts => Err(StoreError::MasterKeyUnknown),
            Under::Check(_) => Ok(()),
            #[cfg(test)]
            Under::Unchecked => Ok(()),
        }
    }
}

impl Store {
    pub async fn master_check(&self) -> Result<Option<Vec<u8>>, StoreError> {
        let stored = match &*self.backend {
            Backend::Sqlite(db) => db.check_value(NAME).await?,
            Backend::Postgres(db) => db.check_value(NAME).await?,
        };
        Ok(stored.map(decoded))
    }

    /// The check value from before the last rotation.
    pub(crate) async fn master_check_before(&self) -> Result<Option<Vec<u8>>, StoreError> {
        let stored = match &*self.backend {
            Backend::Sqlite(db) => db.check_value(BEFORE).await?,
            Backend::Postgres(db) => db.check_value(BEFORE).await?,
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
pub(super) fn decoded(text: String) -> Vec<u8> {
    STANDARD.decode(text).unwrap_or_default()
}
