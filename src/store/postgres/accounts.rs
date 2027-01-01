//! The SQL of the provider accounts.

use sqlx::Row;
use sqlx::postgres::{PgConnection, PgRow};

use super::errors::duplicate_or;
use super::{Postgres, begin, check};
use crate::store::accounts::{API_KEY_KIND, CHATGPT_KIND, check_order};
use crate::store::master::Under;
use crate::store::{Account, AccountKind, StoreError};

impl Postgres {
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
            Box::pin(async move {
                let mut tx = lock_accounts(conn, &provider).await?;
                check::allow(&mut tx, &under).await?;
                let added = sqlx::query(
                    "INSERT INTO accounts (provider, name, kind, secret, position)
                 SELECT $1, $2, $3, $4, COALESCE(MAX(position) + 1, 0)
                 FROM accounts WHERE provider = $1
                 RETURNING id, provider, name, kind, position, enabled, disabled_reason",
                )
                .bind(provider)
                .bind(name)
                .bind(API_KEY_KIND)
                .bind(secret)
                .fetch_one(&mut *tx)
                .await
                .map_err(|error| duplicate_or(error, StoreError::DuplicateAccount))?;
                let added = account(&added)?;
                tx.commit().await?;
                Ok(added)
            })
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
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                check::allow(&mut tx, &under).await?;
                let done = sqlx::query(
                    "UPDATE accounts SET secret = $2, enabled = TRUE, disabled_reason = NULL
                     WHERE id = $1 AND kind <> $3 AND NOT deleted",
                )
                .bind(id)
                .bind(secret)
                .bind(CHATGPT_KIND)
                .execute(&mut *tx)
                .await?;
                if done.rows_affected() == 0 {
                    let kind = sqlx::query_scalar::<_, String>(
                        "SELECT kind FROM accounts WHERE id = $1 AND NOT deleted",
                    )
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?;
                    return Err(match kind {
                        Some(_) => StoreError::ChatGptAccount,
                        None => StoreError::NoSuchAccount,
                    });
                }
                tx.commit().await?;
                Ok(())
            })
        })
        .await
    }

    pub(in crate::store) async fn delete_account(&self, id: i64) -> Result<(), StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                // The account is written before the claim, the lock order a
                // refresh uses, so a deletion and a refresh cannot deadlock.
                let done = sqlx::query(
                    "UPDATE accounts SET deleted = TRUE, enabled = FALSE,
                         secret = ''::bytea, disabled_reason = 'deleted by operator',
                         name = name || '#' || id::text
                     WHERE id = $1 AND NOT deleted",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                if done.rows_affected() == 0 {
                    return Err(StoreError::NoSuchAccount);
                }
                sqlx::query("DELETE FROM refresh_claims WHERE account_id = $1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok(())
            })
        })
        .await
    }

    pub(in crate::store) async fn accounts(
        &self,
        provider: Option<&str>,
    ) -> Result<Vec<Account>, StoreError> {
        let provider = provider.map(str::to_string);
        self.run(move |conn| {
            Box::pin(async move {
                let rows = sqlx::query(
                    "SELECT id, provider, name, kind, position, enabled, disabled_reason
                 FROM accounts WHERE ($1::text IS NULL OR provider = $1) AND NOT deleted
                 ORDER BY provider, position",
                )
                .bind(provider)
                .fetch_all(conn)
                .await?;
                rows.iter().map(account).collect()
            })
        })
        .await
    }

    pub(in crate::store) async fn account_secret(
        &self,
        id: i64,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let secret = sqlx::query_scalar("SELECT secret FROM accounts WHERE id = $1")
                    .bind(id)
                    .fetch_optional(conn)
                    .await?;
                Ok(secret)
            })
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
            Box::pin(async move {
                let done = sqlx::query(
                    "UPDATE accounts SET enabled = $2, disabled_reason = $3
                     WHERE id = $1 AND NOT deleted AND (NOT $2 OR octet_length(secret) > 0)",
                )
                .bind(id)
                .bind(enabled)
                .bind(reason)
                .execute(&mut *conn)
                .await?;
                let changed = done.rows_affected() > 0;
                if !changed && enabled {
                    let kind = sqlx::query_scalar::<_, String>(
                        "SELECT kind FROM accounts WHERE id = $1 AND NOT deleted",
                    )
                    .bind(id)
                    .fetch_optional(conn)
                    .await?;
                    if let Some(kind) = kind.as_deref().and_then(AccountKind::from_name) {
                        return Err(StoreError::NoSecret(kind));
                    }
                }
                Ok(changed)
            })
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
            Box::pin(async move {
                let done = sqlx::query(
                    "UPDATE accounts SET enabled = FALSE, disabled_reason = $3
                     WHERE id = $1 AND secret = $2 AND (enabled OR NOT $4)",
                )
                .bind(id)
                .bind(sealed)
                .bind(reason)
                .bind(only_enabled)
                .execute(conn)
                .await?;
                Ok(done.rows_affected() > 0)
            })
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
            Box::pin(async move {
                let mut tx = lock_accounts(conn, &provider).await?;
                let existing = sqlx::query_scalar(
                    "SELECT name FROM accounts WHERE provider = $1 AND NOT deleted",
                )
                .bind(&provider)
                .fetch_all(&mut *tx)
                .await?;
                check_order(&names, existing)?;
                for (name, position) in names.iter().zip(0_i64..) {
                    sqlx::query(
                        "UPDATE accounts SET position = $3
                         WHERE provider = $1 AND name = $2 AND NOT deleted",
                    )
                    .bind(&provider)
                    .bind(name)
                    .bind(position)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                Ok(())
            })
        })
        .await
    }
}

/// A transaction that holds the provider's accounts against every other one
/// that adds to or reorders them.
pub(super) async fn lock_accounts<'c>(
    conn: &'c mut PgConnection,
    provider: &str,
) -> Result<sqlx::Transaction<'c, sqlx::Postgres>, StoreError> {
    let mut tx = begin(conn).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('torii-accounts/' || $1, 0))")
        .bind(provider)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub(super) fn account(row: &PgRow) -> Result<Account, StoreError> {
    let kind: &str = row.try_get(3)?;
    let kind = AccountKind::from_name(kind)
        .ok_or_else(|| sqlx::Error::Decode("an unknown account kind".into()))?;
    Ok(Account {
        id: row.try_get(0)?,
        provider: row.try_get(1)?,
        name: row.try_get(2)?,
        kind,
        position: row.try_get(4)?,
        enabled: row.try_get(5)?,
        disabled_reason: row.try_get(6)?,
    })
}
