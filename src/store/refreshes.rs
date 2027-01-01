//! Sign-ins, and the claims that let one instance at a time refresh an
//! account's tokens. Times are milliseconds from the gateway's `Clock`.

use super::master::Under;
use super::{Account, Backend, Store, StoreError};

impl Store {
    /// Adds an enabled `chatgpt` account after the provider's existing ones.
    /// Where one of that name exists, it gets the secret, is enabled and keeps
    /// its id and position; an `api_key` account of that name is a duplicate.
    /// `check` is as for `add_account_under_known_key`.
    pub async fn sign_in_account(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
        check: Option<&[u8]>,
    ) -> Result<Account, StoreError> {
        let under = Under::new(check);
        match &*self.backend {
            Backend::Sqlite(db) => {
                db.sign_in_account(provider, name, sealed_secret, under)
                    .await
            }
            Backend::Postgres(db) => {
                db.sign_in_account(provider, name, sealed_secret, under)
                    .await
            }
        }
    }

    /// Replaces the secret while the stored one is still `old`, and says
    /// whether it did. The fence of the refresh goes with it, in one step, so
    /// that no process can end between the two. Nothing else about the account
    /// changes.
    pub async fn refreshed(
        &self,
        id: i64,
        old: &[u8],
        new: &[u8],
        check: Option<&[u8]>,
    ) -> Result<bool, StoreError> {
        let under = Under::new(check);
        match &*self.backend {
            Backend::Sqlite(db) => db.refreshed(id, old, new, under).await,
            Backend::Postgres(db) => db.refreshed(id, old, new, under).await,
        }
    }

    /// Gives the right to refresh the account to `holder` until `until`, and
    /// says whether it did. A claim that has ended (`until <= now`) can be
    /// taken by anyone, its holder too. One statement decides, so two holders
    /// never both get it.
    pub async fn claim_refresh(
        &self,
        id: i64,
        holder: &str,
        now: i64,
        until: i64,
    ) -> Result<bool, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.claim_refresh(id, holder, now, until).await,
            Backend::Postgres(db) => db.claim_refresh(id, holder, now, until).await,
        }
    }

    /// Before contacting the issuer, turn the unexpired owned claim into a
    /// durable fence for this exact secret. It cannot be taken over on expiry.
    /// An unresolved exchange must be reconciled or superseded by a sign-in.
    pub async fn fence_refresh(
        &self,
        id: i64,
        holder: &str,
        sealed: &[u8],
        now: i64,
    ) -> Result<bool, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.fence_refresh(id, holder, sealed, now).await,
            Backend::Postgres(db) => db.fence_refresh(id, holder, sealed, now).await,
        }
    }

    /// Whether the account is enabled, its sealed secret, and whether it is
    /// fenced (an issuer exchange is unresolved or refused): one read. `None`
    /// when there is no such account.
    pub async fn account_state(
        &self,
        id: i64,
    ) -> Result<Option<(bool, Vec<u8>, bool)>, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.account_state(id).await,
            Backend::Postgres(db) => db.account_state(id).await,
        }
    }

    /// Records that the issuer refused the account's secret `sealed` for good,
    /// where it is still the secret. It outlasts every claim, and a new
    /// sign-in removes it; enabling alone does not.
    pub async fn mark_refresh_ended(&self, id: i64, sealed: &[u8]) -> Result<(), StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.mark_refresh_ended(id, sealed).await,
            Backend::Postgres(db) => db.mark_refresh_ended(id, sealed).await,
        }
    }

    /// Ends the claim if `holder` still has it.
    pub async fn release_refresh(&self, id: i64, holder: &str) -> Result<(), StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.release_refresh(id, holder).await,
            Backend::Postgres(db) => db.release_refresh(id, holder).await,
        }
    }
}

#[cfg(test)]
mod tests;
