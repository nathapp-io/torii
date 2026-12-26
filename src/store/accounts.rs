//! Provider accounts. Secrets arrive sealed and are never opened here.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::{Store, StoreError, is_unique_violation};

const API_KEY_KIND: &str = "api_key";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountKind {
    ApiKey,
}

impl FromSql for AccountKind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            API_KEY_KIND => Ok(AccountKind::ApiKey),
            _ => Err(FromSqlError::InvalidType),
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
    /// Adds an enabled account after the provider's existing ones.
    pub fn add_account(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
    ) -> Result<Account, StoreError> {
        let mut conn = self.conn()?;
        // `query_row` discards a failure of an autocommit, so commit explicitly.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let added = tx
            .query_row(
                "INSERT INTO accounts (provider, name, kind, secret, position)
                 SELECT ?1, ?2, ?3, ?4, COALESCE(MAX(position) + 1, 0)
                 FROM accounts WHERE provider = ?1
                 RETURNING id, provider, name, kind, position, enabled, disabled_reason",
                params![provider, name, API_KEY_KIND, sealed_secret],
                account,
            )
            .map_err(|error| {
                if is_unique_violation(&error) {
                    StoreError::DuplicateAccount
                } else {
                    error.into()
                }
            })?;
        tx.commit()?;
        Ok(added)
    }

    /// Accounts of one provider, or of all, by provider and then position.
    pub fn list_accounts(&self, provider: Option<&str>) -> Result<Vec<Account>, StoreError> {
        let conn = self.conn()?;
        let mut statement = conn.prepare(
            "SELECT id, provider, name, kind, position, enabled, disabled_reason
             FROM accounts WHERE ?1 IS NULL OR provider = ?1
             ORDER BY provider, position",
        )?;
        let rows = statement.query_map(params![provider], account)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The secret exactly as it was stored, still sealed.
    pub fn account_secret(&self, id: i64) -> Result<Vec<u8>, StoreError> {
        self.conn()?
            .query_row(
                "SELECT secret FROM accounts WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::NoSuchAccount)
    }

    /// Enabling clears any recorded reason. Returns false when there is no
    /// account with that id.
    pub fn set_account_enabled(
        &self,
        id: i64,
        enabled: bool,
        reason: Option<&str>,
    ) -> Result<bool, StoreError> {
        let reason = reason.filter(|_| !enabled);
        let changed = self.conn()?.execute(
            "UPDATE accounts SET enabled = ?2, disabled_reason = ?3 WHERE id = ?1",
            params![id, enabled, reason],
        )?;
        Ok(changed > 0)
    }

    /// Reorders a provider's accounts. `names` must be exactly its accounts.
    pub fn set_account_order(&self, provider: &str, names: &[String]) -> Result<(), StoreError> {
        let mut conn = self.conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut wanted: Vec<&str> = names.iter().map(String::as_str).collect();
        wanted.sort_unstable();
        if wanted != sorted_names(&tx, provider)? {
            return Err(StoreError::AccountOrder);
        }
        for (name, position) in names.iter().zip(0_i64..) {
            tx.execute(
                "UPDATE accounts SET position = ?3 WHERE provider = ?1 AND name = ?2",
                params![provider, name, position],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn sorted_names(conn: &Connection, provider: &str) -> rusqlite::Result<Vec<String>> {
    // SQLite's default collation and Rust's `str` ordering are both bytewise.
    let mut statement =
        conn.prepare("SELECT name FROM accounts WHERE provider = ?1 ORDER BY name")?;
    let rows = statement.query_map(params![provider], |row| row.get(0))?;
    rows.collect()
}

fn account(row: &Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get(0)?,
        provider: row.get(1)?,
        name: row.get(2)?,
        kind: row.get(3)?,
        position: row.get(4)?,
        enabled: row.get(5)?,
        disabled_reason: row.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with(names: &[&str]) -> Store {
        let s = Store::open_in_memory().unwrap();
        for name in names {
            s.add_account("anthropic", name, name.as_bytes()).unwrap();
        }
        s
    }

    fn listed(s: &Store, provider: Option<&str>) -> Vec<(String, String, i64)> {
        s.list_accounts(provider)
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

    #[test]
    fn accounts_keep_insertion_order_then_follow_set_order() {
        let s = store_with(&["one", "two", "three"]);
        assert_eq!(
            listed(&s, Some("anthropic")),
            [
                row("anthropic", "one", 0),
                row("anthropic", "two", 1),
                row("anthropic", "three", 2),
            ]
        );

        s.set_account_order("anthropic", &order(&["three", "one", "two"]))
            .unwrap();

        assert_eq!(
            listed(&s, Some("anthropic")),
            [
                row("anthropic", "three", 0),
                row("anthropic", "one", 1),
                row("anthropic", "two", 2),
            ]
        );
    }

    #[test]
    fn providers_are_ordered_and_positioned_independently() {
        let s = store_with(&["one"]);
        s.add_account("openai", "one", b"x").unwrap();
        s.add_account("anthropic", "two", b"y").unwrap();

        assert_eq!(
            listed(&s, None),
            [
                row("anthropic", "one", 0),
                row("anthropic", "two", 1),
                row("openai", "one", 0),
            ]
        );
        assert_eq!(listed(&s, Some("openai")), [row("openai", "one", 0)]);
    }

    #[test]
    fn added_account_is_enabled_and_keeps_the_sealed_bytes() {
        let s = Store::open_in_memory().unwrap();
        let sealed = [0u8, 255, 1, 2];

        let account = s.add_account("anthropic", "one", &sealed).unwrap();

        assert_eq!(account.kind, AccountKind::ApiKey);
        assert!(account.enabled);
        assert_eq!(account.disabled_reason, None);
        assert_eq!(
            s.list_accounts(None).unwrap(),
            std::slice::from_ref(&account)
        );
        assert_eq!(s.account_secret(account.id).unwrap(), sealed);
        assert!(matches!(
            s.account_secret(account.id + 1),
            Err(StoreError::NoSuchAccount)
        ));
    }

    #[test]
    fn a_failed_commit_is_an_error() {
        let s = Store::open_in_memory().unwrap();
        // A deferred foreign key is only checked at commit, so the insert and
        // its returned row succeed and the commit then fails.
        s.conn()
            .unwrap()
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE parent (id INTEGER PRIMARY KEY);
                 CREATE TABLE child (
                     parent_id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED
                 );
                 CREATE TRIGGER fail_commit AFTER INSERT ON accounts
                 BEGIN INSERT INTO child VALUES (1); END;",
            )
            .unwrap();

        let result = s.add_account("anthropic", "one", b"x");

        assert!(matches!(result, Err(StoreError::Database(_))), "{result:?}");
        assert!(s.list_accounts(None).unwrap().is_empty());
    }

    #[test]
    fn duplicate_name_within_a_provider_is_an_error() {
        let s = store_with(&["one"]);

        let result = s.add_account("anthropic", "one", b"x");

        assert!(matches!(result, Err(StoreError::DuplicateAccount)));
        assert_eq!(s.list_accounts(None).unwrap().len(), 1);
    }

    #[test]
    fn set_order_rejects_missing_or_unknown_names() {
        let s = store_with(&["one", "two"]);
        let before = listed(&s, None);

        for names in [
            &["two"][..],
            &["two", "one", "four"],
            &["two", "four"],
            &["two", "two"],
            &["two", "one", "one"],
            &[],
        ] {
            let result = s.set_account_order("anthropic", &order(names));
            assert!(matches!(result, Err(StoreError::AccountOrder)), "{names:?}");
        }
        assert_eq!(listed(&s, None), before);
    }

    #[test]
    fn disable_records_reason_and_enable_clears_it() {
        let s = store_with(&["one"]);
        let id = s.list_accounts(None).unwrap()[0].id;
        let state = || {
            let account = s.list_accounts(None).unwrap().remove(0);
            (account.enabled, account.disabled_reason)
        };

        assert!(s.set_account_enabled(id, false, Some("401")).unwrap());
        assert_eq!(state(), (false, Some("401".to_string())));

        assert!(s.set_account_enabled(id, true, Some("ignored")).unwrap());
        assert_eq!(state(), (true, None));

        assert!(!s.set_account_enabled(id + 1, false, None).unwrap());
    }
}
