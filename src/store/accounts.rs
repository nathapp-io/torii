//! Provider accounts. Secrets arrive sealed and are never opened here.

use super::{Backend, Store, StoreError};

pub(super) const API_KEY_KIND: &str = "api_key";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountKind {
    ApiKey,
}

impl AccountKind {
    /// The kind a backend stores as `name`.
    pub(super) fn from_name(name: &str) -> Option<AccountKind> {
        (name == API_KEY_KIND).then_some(AccountKind::ApiKey)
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
    /// Adds an enabled account after the provider's existing ones.
    pub async fn add_account(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
    ) -> Result<Account, StoreError> {
        self.insert_account(provider, name, sealed_secret, false)
            .await
    }

    /// `add_account` for a secret the running gateway has sealed. It is refused
    /// while there are accounts and no check value: a secret sealed with
    /// another key than theirs would let a later start take that key for the
    /// database's.
    pub async fn add_account_under_known_key(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
    ) -> Result<Account, StoreError> {
        self.insert_account(provider, name, sealed_secret, true)
            .await
    }

    async fn insert_account(
        &self,
        provider: &str,
        name: &str,
        secret: &[u8],
        known: bool,
    ) -> Result<Account, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.insert_account(provider, name, secret, known).await,
            Backend::Postgres(db) => db.insert_account(provider, name, secret, known).await,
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

    /// Enabling clears any recorded reason. Returns false when there is no
    /// account with that id.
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
mod tests {
    use super::*;
    use crate::testdb::TestDb;
    use futures_util::future::join_all;

    async fn store_with(names: &[&str]) -> (TestDb, Store) {
        let db = TestDb::temporary().await;
        let s = db.store().await;
        for name in names {
            s.add_account("anthropic", name, name.as_bytes())
                .await
                .unwrap();
        }
        (db, s)
    }

    async fn listed(s: &Store, provider: Option<&str>) -> Vec<(String, String, i64)> {
        s.list_accounts(provider)
            .await
            .unwrap()
            .into_iter()
            .map(|a| (a.provider, a.name, a.position))
            .collect()
    }

    fn row(provider: &str, name: &str, position: i64) -> (String, String, i64) {
        (provider.to_string(), name.to_string(), position)
    }

    fn order(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[tokio::test]
    async fn accounts_keep_insertion_order_then_follow_set_order() {
        let (_db, s) = store_with(&["one", "two", "three"]).await;
        assert_eq!(
            listed(&s, Some("anthropic")).await,
            [
                row("anthropic", "one", 0),
                row("anthropic", "two", 1),
                row("anthropic", "three", 2),
            ]
        );

        s.set_account_order("anthropic", &order(&["three", "one", "two"]))
            .await
            .unwrap();

        assert_eq!(
            listed(&s, Some("anthropic")).await,
            [
                row("anthropic", "three", 0),
                row("anthropic", "one", 1),
                row("anthropic", "two", 2),
            ]
        );
    }

    #[tokio::test]
    async fn providers_are_ordered_and_positioned_independently() {
        let (_db, s) = store_with(&["one"]).await;
        s.add_account("openai", "one", b"x").await.unwrap();
        s.add_account("anthropic", "two", b"y").await.unwrap();

        assert_eq!(
            listed(&s, None).await,
            [
                row("anthropic", "one", 0),
                row("anthropic", "two", 1),
                row("openai", "one", 0),
            ]
        );
        assert_eq!(listed(&s, Some("openai")).await, [row("openai", "one", 0)]);
    }

    #[tokio::test]
    async fn added_account_is_enabled_and_keeps_the_sealed_bytes() {
        let db = TestDb::temporary().await;
        let s = db.store().await;
        let sealed = [0u8, 255, 1, 2];

        let account = s.add_account("anthropic", "one", &sealed).await.unwrap();

        assert_eq!(account.kind, AccountKind::ApiKey);
        assert!(account.enabled);
        assert_eq!(account.disabled_reason, None);
        assert_eq!(
            s.list_accounts(None).await.unwrap(),
            std::slice::from_ref(&account)
        );
        assert_eq!(s.account_secret(account.id).await.unwrap(), sealed);
        assert!(matches!(
            s.account_secret(account.id + 1).await,
            Err(StoreError::NoSuchAccount)
        ));
    }

    #[tokio::test]
    async fn a_failed_commit_is_an_error() {
        let db = TestDb::temporary().await;
        let s = db.store().await;
        // A check that is deferred to the commit, so the insert and its returned
        // row succeed and the commit then fails.
        db.execute(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE child (
                 parent_id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED
             );
             CREATE TRIGGER fail_commit AFTER INSERT ON accounts
             BEGIN INSERT INTO child VALUES (1); END;",
            "CREATE FUNCTION fail_commit() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE check_violation; END $$;
             CREATE CONSTRAINT TRIGGER fail_commit AFTER INSERT ON accounts
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_commit();",
        )
        .await;
        // `PRAGMA foreign_keys` holds for one connection, the store's own.
        if !db.is_postgres() {
            s.conn()
                .unwrap()
                .execute_batch("PRAGMA foreign_keys = ON")
                .unwrap();
        }

        let result = s.add_account("anthropic", "one", b"x").await;

        let failed = match &result {
            Err(StoreError::Postgres(_)) => db.is_postgres(),
            Err(StoreError::Sqlite(_)) => !db.is_postgres(),
            _ => false,
        };
        assert!(failed, "{result:?}");
        assert!(s.list_accounts(None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn duplicate_name_within_a_provider_is_an_error() {
        let (_db, s) = store_with(&["one"]).await;

        let result = s.add_account("anthropic", "one", b"x").await;

        assert!(matches!(result, Err(StoreError::DuplicateAccount)));
        assert_eq!(s.list_accounts(None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn accounts_added_at_once_get_places_of_their_own() {
        let db = TestDb::temporary().await;
        let stores = [db.store().await, db.store().await];
        let names = order(&["a", "b", "c", "d", "e", "f", "g", "h"]);

        let added = join_all(
            names
                .iter()
                .zip(stores.iter().cycle())
                .map(|(name, s)| s.add_account("anthropic", name, b"x")),
        )
        .await;

        let mut positions: Vec<i64> = added.into_iter().map(|a| a.unwrap().position).collect();
        positions.sort_unstable();
        assert_eq!(positions, [0, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[tokio::test]
    async fn set_order_rejects_missing_or_unknown_names() {
        let (_db, s) = store_with(&["one", "two"]).await;
        let before = listed(&s, None).await;

        for names in [
            &["two"][..],
            &["two", "one", "four"],
            &["two", "four"],
            &["two", "two"],
            &["two", "one", "one"],
            &[],
        ] {
            let result = s.set_account_order("anthropic", &order(names)).await;
            assert!(matches!(result, Err(StoreError::AccountOrder)), "{names:?}");
        }
        assert_eq!(listed(&s, None).await, before);
    }

    #[tokio::test]
    async fn disable_records_reason_and_enable_clears_it() {
        let (_db, s) = store_with(&["one"]).await;
        let id = s.list_accounts(None).await.unwrap()[0].id;
        let state = async || {
            let account = s.list_accounts(None).await.unwrap().remove(0);
            (account.enabled, account.disabled_reason)
        };

        assert!(s.set_account_enabled(id, false, Some("401")).await.unwrap());
        assert_eq!(state().await, (false, Some("401".to_string())));

        assert!(
            s.set_account_enabled(id, true, Some("ignored"))
                .await
                .unwrap()
        );
        assert_eq!(state().await, (true, None));

        assert!(!s.set_account_enabled(id + 1, false, None).await.unwrap());
    }
}
