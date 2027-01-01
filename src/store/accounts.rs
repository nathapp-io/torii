//! Provider accounts. Secrets arrive sealed and are never opened here.

use super::master::Under;
use super::{Backend, Store, StoreError};

pub(super) const API_KEY_KIND: &str = "api_key";
pub(super) const CHATGPT_KIND: &str = "chatgpt";

/// The kind a reply that does not name one is taken as: a gateway older than
/// ChatGPT accounts has only `api_key` ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccountKind {
    #[default]
    ApiKey,
    ChatGpt,
}

impl AccountKind {
    /// The kind a backend stores as `name`.
    pub(super) fn from_name(name: &str) -> Option<AccountKind> {
        match name {
            API_KEY_KIND => Some(AccountKind::ApiKey),
            CHATGPT_KIND => Some(AccountKind::ChatGpt),
            _ => None,
        }
    }

    /// The name a backend stores it as.
    pub(crate) fn stored(self) -> &'static str {
        match self {
            AccountKind::ApiKey => API_KEY_KIND,
            AccountKind::ChatGpt => CHATGPT_KIND,
        }
    }

    /// How an operator gives an account of this kind a secret.
    pub fn without_secret(self) -> &'static str {
        match self {
            AccountKind::ApiKey => "give it one with `torii account replace`",
            AccountKind::ChatGpt => "sign in with `torii account login`",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: i64,
    pub provider: String,
    pub name: String,
    pub kind: AccountKind,
    pub position: i64,
    pub enabled: bool,
    pub disabled_reason: Option<String>,
}

impl Store {
    /// `add_account_under_known_key` for the tests inside the library, which
    /// have no running gateway: nothing is compared.
    #[cfg(test)]
    pub(crate) async fn add_account(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
    ) -> Result<Account, StoreError> {
        self.insert_account(provider, name, sealed_secret, Under::Unchecked)
            .await
    }

    /// Adds an enabled account after the provider's existing ones, for a secret
    /// the running gateway has sealed. `check` is the check value its key opened
    /// at start. It is refused unless that is still the stored one, and, where
    /// there was none, while there are accounts: a secret sealed with another
    /// key than theirs would let a later start take that key for the database's.
    pub async fn add_account_under_known_key(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
        check: Option<&[u8]>,
    ) -> Result<Account, StoreError> {
        let under = Under::new(check);
        self.insert_account(provider, name, sealed_secret, under)
            .await
    }

    /// Gives the account a new secret, sealed by the running gateway, and
    /// enables it. `check` is as for `add_account_under_known_key`.
    pub async fn replace_account_secret(
        &self,
        id: i64,
        sealed_secret: &[u8],
        check: Option<&[u8]>,
    ) -> Result<(), StoreError> {
        let under = Under::new(check);
        match &*self.backend {
            Backend::Sqlite(db) => db.replace_account_secret(id, sealed_secret, under).await,
            Backend::Postgres(db) => db.replace_account_secret(id, sealed_secret, under).await,
        }
    }

    /// Deletes an account for good. Its row stays, marked, with no secret and
    /// under a name that frees the old one (`name#id`), for the ledger and for
    /// requests that already listed it.
    pub async fn delete_account(&self, id: i64) -> Result<(), StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.delete_account(id).await,
            Backend::Postgres(db) => db.delete_account(id).await,
        }
    }

    async fn insert_account(
        &self,
        provider: &str,
        name: &str,
        secret: &[u8],
        under: Under,
    ) -> Result<Account, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.insert_account(provider, name, secret, under).await,
            Backend::Postgres(db) => db.insert_account(provider, name, secret, under).await,
        }
    }

    /// Accounts of one provider, or of all, by provider and then position.
    pub async fn list_accounts(&self, provider: Option<&str>) -> Result<Vec<Account>, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.accounts(provider).await,
            Backend::Postgres(db) => db.accounts(provider).await,
        }
    }

    /// The secret exactly as it was stored, still sealed.
    pub async fn account_secret(&self, id: i64) -> Result<Vec<u8>, StoreError> {
        let secret = match &*self.backend {
            Backend::Sqlite(db) => db.account_secret(id).await?,
            Backend::Postgres(db) => db.account_secret(id).await?,
        };
        secret.ok_or(StoreError::NoSuchAccount)
    }

    /// Enabling clears any recorded reason, and is refused for an account
    /// without a secret. Returns false when there is no account with that id.
    pub async fn set_account_enabled(
        &self,
        id: i64,
        enabled: bool,
        reason: Option<&str>,
    ) -> Result<bool, StoreError> {
        let reason = reason.filter(|_| !enabled);
        match &*self.backend {
            Backend::Sqlite(db) => db.set_account_enabled(id, enabled, reason).await,
            Backend::Postgres(db) => db.set_account_enabled(id, enabled, reason).await,
        }
    }

    /// Disables the account for `reason` if its stored secret is still
    /// `sealed`: one that has been replaced since is left as it is.
    pub async fn disable_account_holding(
        &self,
        id: i64,
        sealed: &[u8],
        reason: &str,
    ) -> Result<(), StoreError> {
        self.disable_holding(id, sealed, reason, false).await?;
        Ok(())
    }

    /// The same, but leaves one that is disabled already with its reason. False
    /// when nothing changed.
    pub async fn disable_enabled_account_holding(
        &self,
        id: i64,
        sealed: &[u8],
        reason: &str,
    ) -> Result<bool, StoreError> {
        self.disable_holding(id, sealed, reason, true).await
    }

    async fn disable_holding(
        &self,
        id: i64,
        sealed: &[u8],
        reason: &str,
        only_enabled: bool,
    ) -> Result<bool, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.disable_holding(id, sealed, reason, only_enabled).await,
            Backend::Postgres(db) => db.disable_holding(id, sealed, reason, only_enabled).await,
        }
    }

    /// Reorders a provider's accounts. `names` must be exactly its accounts.
    pub async fn set_account_order(
        &self,
        provider: &str,
        names: &[String],
    ) -> Result<(), StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.set_account_order(provider, names).await,
            Backend::Postgres(db) => db.set_account_order(provider, names).await,
        }
    }
}

/// Refuses a new order unless it names each of `existing` exactly once.
pub(super) fn check_order(names: &[String], mut existing: Vec<String>) -> Result<(), StoreError> {
    let mut wanted: Vec<&String> = names.iter().collect();
    wanted.sort_unstable();
    existing.sort_unstable();
    if wanted.into_iter().eq(&existing) {
        Ok(())
    } else {
        Err(StoreError::AccountOrder)
    }
}

#[cfg(test)]
mod tests;
