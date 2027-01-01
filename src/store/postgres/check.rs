//! The master key check value in `meta`.

use sqlx::postgres::PgConnection;

use super::Postgres;
use crate::store::StoreError;
use crate::store::master::{HAS_ACCOUNTS, NAME, Under};

const SELECT: &str = "SELECT value FROM meta WHERE name = $1";

impl Postgres {
    pub(in crate::store) async fn check_value(
        &self,
        name: &'static str,
    ) -> Result<Option<String>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let found = sqlx::query_scalar(SELECT).bind(name);
                Ok(found.fetch_optional(conn).await?)
            })
        })
        .await
    }

    pub(in crate::store) async fn keep_master_check(
        &self,
        value: String,
    ) -> Result<String, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                // Waits for another that is storing one, and then does nothing.
                sqlx::query(
                    "INSERT INTO meta (name, value) VALUES ($1, $2)
                     ON CONFLICT (name) DO NOTHING",
                )
                .bind(NAME)
                .bind(value)
                .execute(&mut *conn)
                .await?;
                // A statement of its own, which sees what the other stored.
                let stored = sqlx::query_scalar(SELECT).bind(NAME);
                Ok(stored.fetch_one(conn).await?)
            })
        })
        .await
    }

    pub(in crate::store) async fn replace_master_check(
        &self,
        value: String,
    ) -> Result<(), StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE meta SET value = $2
                     WHERE name = $1 AND NOT EXISTS (SELECT 1 FROM accounts WHERE deleted = FALSE)",
                )
                .bind(NAME)
                .bind(value)
                .execute(conn)
                .await?;
                Ok(())
            })
        })
        .await
    }
}

/// `Under::allow` on what the transaction on `tx` sees. The check value stays
/// locked to its end, so that it cannot be changed before the commit.
pub(super) async fn allow(tx: &mut PgConnection, under: &Under) -> Result<(), StoreError> {
    let sql = "SELECT value FROM meta WHERE name = $1 FOR SHARE";
    let stored = sqlx::query_scalar(sql).bind(NAME);
    let stored = stored.fetch_optional(&mut *tx).await?;
    let has_accounts = sqlx::query_scalar(HAS_ACCOUNTS).fetch_one(tx).await?;
    under.allow(stored, has_accounts)
}
