//! The conversations bound to an account, where the database keeps them:
//! PostgreSQL, so that every instance asks the same account first. A SQLite
//! store keeps them in the pool's memory, as it always has.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use super::ledger::millis;
use super::postgres::Postgres;
use super::{Backend, Store, StoreError};

/// A binding lives this long after its last use.
pub(crate) const LIFETIME: Duration = Duration::from_secs(3600);
/// An unchanged binding is written again only when it is at least this old.
pub(crate) const REFRESH: Duration = Duration::from_secs(300);

/// The bindings of a database that other instances share. Only PostgreSQL has
/// them: on SQLite `Store::shared_sessions` gives none.
#[derive(Clone)]
pub(crate) struct SharedSessions(Postgres);

impl Store {
    /// The bindings, on a database that several instances use.
    pub(crate) fn shared_sessions(&self) -> Option<SharedSessions> {
        match &*self.backend {
            Backend::Sqlite(_) => None,
            Backend::Postgres(db) => Some(SharedSessions(db.clone())),
        }
    }
}

impl SharedSessions {
    /// The account the conversation is bound to, if a live row names one.
    pub(crate) async fn bound(
        &self,
        provider: &str,
        session: &[u8; 32],
        now: SystemTime,
    ) -> Result<Option<i64>, StoreError> {
        self.0.session_bound(provider, session, millis(now)).await
    }

    /// Writes the account that answered, as the row and what the request read
    /// allow.
    pub(crate) async fn bind(
        &self,
        provider: &str,
        session: &[u8; 32],
        read: Option<i64>,
        account_id: i64,
        now: SystemTime,
    ) -> Result<(), StoreError> {
        self.0
            .session_bind(provider, session, read, account_id, millis(now))
            .await
    }

    /// Deletes the rows that have expired.
    pub(crate) async fn expired(&self, now: SystemTime) -> Result<(), StoreError> {
        self.0.sessions_expired(millis(now)).await
    }

    /// The number of live sessions bound to each account that has any.
    pub(crate) async fn counts(&self, now: SystemTime) -> Result<HashMap<i64, u64>, StoreError> {
        self.0.session_counts(millis(now)).await
    }
}
