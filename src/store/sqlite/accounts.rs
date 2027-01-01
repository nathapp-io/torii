//! The SQL of the provider accounts.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::{Sqlite, check, duplicate_or};
use crate::store::accounts::{API_KEY_KIND, CHATGPT_KIND, check_order};
use crate::store::master::Under;
use crate::store::{Account, AccountKind, StoreError};

impl Sqlite {
    pub(in crate::store) async fn insert_account(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
        under: Under,
    ) -> Result<Account, StoreError> {
        let (provider, name) = (provider.to_string(), name.to_string());
        let secret = sealed_secret.to_vec();
        self.run(move |conn| {
            // `query_row` discards a failure of an autocommit, so commit explicitly.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check::allow(&tx, &under)?;
            let added = tx
                .query_row(
                    "INSERT INTO accounts (provider, name, kind, secret, position)
                     SELECT ?1, ?2, ?3, ?4, COALESCE(MAX(position) + 1, 0)
                     FROM accounts WHERE provider = ?1
                     RETURNING id, provider, name, kind, position, enabled, disabled_reason",
                    params![provider, name, API_KEY_KIND, secret],
                    account,
                )
                .map_err(|error| duplicate_or(error, StoreError::DuplicateAccount))?;
            tx.commit()?;
            Ok(added)
        })
        .await
    }

    pub(in crate::store) async fn replace_account_secret(
        &self,
        id: i64,
        sealed_secret: &[u8],
        under: Under,
    ) -> Result<(), StoreError> {
        let secret = sealed_secret.to_vec();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check::allow(&tx, &under)?;
            let changed = tx.execute(
                "UPDATE accounts SET secret = ?2, enabled = 1, disabled_reason = NULL
                 WHERE id = ?1 AND kind <> ?3 AND deleted = 0",
                params![id, secret, CHATGPT_KIND],
            )?;
            if changed == 0 {
                let kind: Option<String> = tx
                    .query_row(
                        "SELECT kind FROM accounts WHERE id = ?1 AND deleted = 0",
                        [id],
                        |row| row.get(0),
                    )
                    .optional()?;
                return Err(match kind {
                    Some(_) => StoreError::ChatGptAccount,
                    None => StoreError::NoSuchAccount,
                });
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Returns `NoSuchAccount` for an unknown or already deleted account.
    pub(in crate::store) async fn delete_account(&self, id: i64) -> Result<(), StoreError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // The account is written before the claim, the lock order a
            // refresh uses, so a deletion and a refresh cannot deadlock.
            let changed = tx.execute(
                "UPDATE accounts SET deleted = 1, enabled = 0, secret = x'',
                     disabled_reason = 'deleted by operator',
                     name = name || '#' || id
                 WHERE id = ?1 AND deleted = 0",
                params![id],
            )?;
            if changed == 0 {
                return Err(StoreError::NoSuchAccount);
            }
            tx.execute(
                "DELETE FROM refresh_claims WHERE account_id = ?1",
                params![id],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub(in crate::store) async fn accounts(
        &self,
        provider: Option<&str>,
    ) -> Result<Vec<Account>, StoreError> {
        let provider = provider.map(str::to_string);
        self.run(move |conn| {
            let mut statement = conn.prepare(
                "SELECT id, provider, name, kind, position, enabled, disabled_reason
                 FROM accounts WHERE (?1 IS NULL OR provider = ?1) AND deleted = 0
                 ORDER BY provider, position",
            )?;
            let rows = statement.query_map(params![provider], account)?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(in crate::store) async fn account_secret(
        &self,
        id: i64,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        self.run(move |conn| {
            let secret = conn
                .query_row(
                    "SELECT secret FROM accounts WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(secret)
        })
        .await
    }

    pub(in crate::store) async fn set_account_enabled(
        &self,
        id: i64,
        enabled: bool,
        reason: Option<&str>,
    ) -> Result<bool, StoreError> {
        let reason = reason.map(str::to_string);
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE accounts SET enabled = ?2, disabled_reason = ?3
                 WHERE id = ?1 AND deleted = 0 AND (NOT ?2 OR length(secret) > 0)",
                params![id, enabled, reason],
            )?;
            if changed == 0 && enabled {
                let kind: Option<AccountKind> = conn
                    .query_row(
                        "SELECT kind FROM accounts WHERE id = ?1 AND deleted = 0",
                        [id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(kind) = kind {
                    return Err(StoreError::NoSecret(kind));
                }
            }
            Ok(changed > 0)
        })
        .await
    }

    pub(in crate::store) async fn disable_holding(
        &self,
        id: i64,
        sealed: &[u8],
        reason: &str,
        only_enabled: bool,
    ) -> Result<bool, StoreError> {
        let (sealed, reason) = (sealed.to_vec(), reason.to_string());
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE accounts SET enabled = 0, disabled_reason = ?3
                 WHERE id = ?1 AND secret = ?2 AND (enabled = 1 OR NOT ?4)",
                params![id, sealed, reason, only_enabled],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub(in crate::store) async fn set_account_order(
        &self,
        provider: &str,
        names: &[String],
    ) -> Result<(), StoreError> {
        let (provider, names) = (provider.to_string(), names.to_vec());
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check_order(&names, account_names(&tx, &provider)?)?;
            for (name, position) in names.iter().zip(0_i64..) {
                tx.execute(
                    "UPDATE accounts SET position = ?3
                     WHERE provider = ?1 AND name = ?2 AND deleted = 0",
                    params![provider, name, position],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }
}

impl FromSql for AccountKind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        AccountKind::from_name(value.as_str()?).ok_or(FromSqlError::InvalidType)
    }
}

pub(super) fn account(row: &Row<'_>) -> rusqlite::Result<Account> {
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

fn account_names(conn: &Connection, provider: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement =
        conn.prepare("SELECT name FROM accounts WHERE provider = ?1 AND deleted = 0")?;
    let rows = statement.query_map(params![provider], |row| row.get(0))?;
    rows.collect()
}
