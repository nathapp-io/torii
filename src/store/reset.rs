//! What a master key reset does to the store, and the copy made before it.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::master::decoded;
use super::{Account, Backend, Store, StoreError};

/// An account a reset has emptied and disabled, as it was before.
pub struct Cleared {
    pub account: Account,
    pub had_secret: bool,
}

/// What a reset did, as its transaction found the accounts.
pub struct Reset {
    pub cleared: Vec<Cleared>,
    /// How many secrets the new key opens, which were kept.
    pub kept: usize,
}

/// The check value a reset has judged the key by.
pub(super) struct Judged(Option<Vec<u8>>);

impl Judged {
    pub(super) fn by(check: &[u8]) -> Judged {
        Judged(Some(check.to_vec()))
    }

    /// Refuses the reset if the value has changed since. `stored` is read in
    /// the transaction that writes.
    pub(super) fn still(&self, stored: Option<String>) -> Result<(), StoreError> {
        match stored.map(decoded) == self.0 {
            true => Ok(()),
            false => Err(StoreError::MasterKeyChanged),
        }
    }

    pub(super) fn found_none(&self) -> bool {
        self.0.is_none()
    }
}

impl Store {
    /// Stores `sealed` as the check value, and empties and disables, with
    /// `reason`, every account without a secret that `opens` says the new key
    /// opens: all or nothing. An account whose secret opens is left as it is.
    /// `judged` is the check value the caller decided on; with another one
    /// stored by now, nothing is changed.
    pub async fn reset_master_key(
        &self,
        sealed: &[u8],
        judged: Option<&[u8]>,
        reason: &str,
        opens: impl Fn(&Account, &[u8]) -> bool + Send + 'static,
    ) -> Result<Reset, StoreError> {
        let (text, judged) = (STANDARD.encode(sealed), Judged(judged.map(<[u8]>::to_vec)));
        match &*self.backend {
            Backend::Sqlite(db) => db.reset_master_key(text, judged, reason, opens).await,
            Backend::Postgres(db) => db.reset_master_key(text, judged, reason, opens).await,
        }
    }

    /// SQLite only: a copy of the whole database in a new file at `path`,
    /// readable by its owner only. It is on disk when this returns, and no part
    /// of it is ever seen at `path`.
    pub async fn copy_to(&self, path: &Path) -> Result<(), StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.copy_to(path).await,
            Backend::Postgres(_) => Err(StoreError::NoCopy),
        }
    }
}
