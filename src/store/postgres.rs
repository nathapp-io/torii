//! The PostgreSQL backend. Like the SQLite one it is given plain values and
//! returns plain rows. No error it gives shows the server's address.

mod check;
mod errors;
mod ledger;
mod pool;
mod schema;
mod target;
#[cfg(test)]
mod tests;
mod why;

use sqlx::Row;
use sqlx::postgres::{PgConnection, PgRow};

use errors::duplicate_or;
pub(super) use errors::{is_about_the_row, shown, trouble};
pub(super) use pool::Postgres;
use pool::begin;
pub use target::{PgTarget, TargetError};

use super::accounts::{API_KEY_KIND, check_order};
use super::keys::KeyRow;
use super::master::KEY_UNKNOWN;
use super::{Account, AccountKind, StoreError};

impl Postgres {
    pub(super) async fn insert_key(
        &self,
        label: &str,
        hash: [u8; 32],
        providers: Option<String>,
        limits: Option<String>,
    ) -> Result<i64, StoreError> {
        let label = label.to_string();
        self.run(move |conn| {
            Box::pin(async move {
                sqlx::query_scalar(
                    "INSERT INTO gateway_keys (label, hash, providers, limits)
                 VALUES ($1, $2, $3, $4) RETURNING id",
                )
                .bind(label)
                .bind(hash.as_slice())
                .bind(providers)
                .bind(limits)
                .fetch_one(conn)
                .await
                .map_err(|error| duplicate_or(error, StoreError::DuplicateLabel))
            })
        })
        .await
    }

    /// The key with that hash and its stored limit list, which may fail to be
    /// read on its own.
    pub(super) async fn key_by_hash(
        &self,
        hash: [u8; 32],
    ) -> Result<Option<(KeyRow, Result<Option<String>, StoreError>)>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let found = sqlx::query(
                    "SELECT id, label, providers, enabled, limits
                 FROM gateway_keys WHERE hash = $1",
                )
                .bind(hash.as_slice())
                .fetch_optional(conn)
                .await?;
                found
                    .map(|row| Ok((key_row(&row)?, row.try_get(4).map_err(StoreError::from))))
                    .transpose()
            })
        })
        .await
    }

    pub(super) async fn keys(&self) -> Result<Vec<KeyRow>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "SELECT id, label, providers, enabled FROM gateway_keys ORDER BY id";
                let rows = sqlx::query(sql).fetch_all(conn).await?;
                rows.iter().map(key_row).collect()
            })
        })
        .await
    }

    pub(super) async fn set_key_enabled(&self, id: i64, enabled: bool) -> Result<bool, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let done = sqlx::query("UPDATE gateway_keys SET enabled = $2 WHERE id = $1")
                    .bind(id)
                    .bind(enabled)
                    .execute(conn)
                    .await?;
                Ok(done.rows_affected() > 0)
            })
        })
        .await
    }

    pub(super) async fn set_key_limits(
        &self,
        id: i64,
        limits: Option<String>,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let done = sqlx::query("UPDATE gateway_keys SET limits = $2 WHERE id = $1")
                    .bind(id)
                    .bind(limits)
                    .execute(conn)
                    .await?;
                Ok(done.rows_affected() > 0)
            })
        })
        .await
    }

    pub(super) async fn key_limits(&self, id: i64) -> Result<Option<String>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let stored: Option<Option<String>> =
                    sqlx::query_scalar("SELECT limits FROM gateway_keys WHERE id = $1")
                        .bind(id)
                        .fetch_optional(conn)
                        .await?;
                Ok(stored.flatten())
            })
        })
        .await
    }

    pub(super) async fn insert_account(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
        known_key: bool,
    ) -> Result<Account, StoreError> {
        let (provider, name) = (provider.to_string(), name.to_string());
        let secret = sealed_secret.to_vec();
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = lock_accounts(conn, &provider).await?;
                let unknown = sqlx::query_scalar(KEY_UNKNOWN);
                if known_key && unknown.fetch_one(&mut *tx).await? {
                    return Err(StoreError::MasterKeyUnknown);
                }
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

    pub(super) async fn accounts(
        &self,
        provider: Option<&str>,
    ) -> Result<Vec<Account>, StoreError> {
        let provider = provider.map(str::to_string);
        self.run(move |conn| {
            Box::pin(async move {
                let rows = sqlx::query(
                    "SELECT id, provider, name, kind, position, enabled, disabled_reason
                 FROM accounts WHERE $1::text IS NULL OR provider = $1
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

    pub(super) async fn account_secret(&self, id: i64) -> Result<Option<Vec<u8>>, StoreError> {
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

    pub(super) async fn set_account_enabled(
        &self,
        id: i64,
        enabled: bool,
        reason: Option<&str>,
    ) -> Result<bool, StoreError> {
        let reason = reason.map(str::to_string);
        self.run(move |conn| {
            Box::pin(async move {
                let done = sqlx::query(
                    "UPDATE accounts SET enabled = $2, disabled_reason = $3 WHERE id = $1",
                )
                .bind(id)
                .bind(enabled)
                .bind(reason)
                .execute(conn)
                .await?;
                Ok(done.rows_affected() > 0)
            })
        })
        .await
    }

    pub(super) async fn set_account_order(
        &self,
        provider: &str,
        names: &[String],
    ) -> Result<(), StoreError> {
        let (provider, names) = (provider.to_string(), names.to_vec());
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = lock_accounts(conn, &provider).await?;
                let existing = sqlx::query_scalar("SELECT name FROM accounts WHERE provider = $1")
                    .bind(&provider)
                    .fetch_all(&mut *tx)
                    .await?;
                check_order(&names, existing)?;
                for (name, position) in names.iter().zip(0_i64..) {
                    sqlx::query(
                        "UPDATE accounts SET position = $3 WHERE provider = $1 AND name = $2",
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
async fn lock_accounts<'c>(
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

fn key_row(row: &PgRow) -> Result<KeyRow, StoreError> {
    Ok(KeyRow {
        id: row.try_get(0)?,
        label: row.try_get(1)?,
        providers: row.try_get(2)?,
        enabled: row.try_get(3)?,
    })
}

fn account(row: &PgRow) -> Result<Account, StoreError> {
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
