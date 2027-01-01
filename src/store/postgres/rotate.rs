//! The rotation of the master key.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::Row;

use super::accounts::account;
use super::reset::commit;
use super::schema::{TIED_STEP, oldest_compatible, raise_mark};
use super::{Postgres, begin};
use crate::store::master::{BEFORE, NAME};
use crate::store::reset::Judged;
use crate::store::{Account, StoreError};

impl Postgres {
    /// Locks as `reset_master_key` does, for the same reasons.
    pub(in crate::store) async fn rotate_master_key(
        &self,
        value: String,
        judged: Judged,
        reseal: impl Fn(&Account, &[u8]) -> Option<Vec<u8>> + Send + 'static,
    ) -> Result<usize, StoreError> {
        let unanswered = Arc::new(AtomicBool::new(false));
        let committing = unanswered.clone();
        let done = self
            .run(move |conn| {
                Box::pin(async move {
                    let mut tx = begin(conn).await?;
                    let sql = "SELECT value FROM meta WHERE name = $1 FOR UPDATE";
                    let stored = sqlx::query_scalar(sql).bind(NAME);
                    judged.still(stored.fetch_optional(&mut *tx).await?)?;
                    sqlx::query("LOCK TABLE accounts IN EXCLUSIVE MODE")
                        .execute(&mut *tx)
                        .await?;
                    let found = sqlx::query(
                        "SELECT id, provider, name, kind, position, enabled, disabled_reason,
                             secret
                         FROM accounts WHERE length(secret) > 0 FOR UPDATE",
                    )
                    .fetch_all(&mut *tx)
                    .await?;
                    for row in &found {
                        let sealed: Vec<u8> = row.try_get(7)?;
                        let account = account(row)?;
                        let new = reseal(&account, &sealed)
                            .ok_or(StoreError::SecretUnopened(account.id))?;
                        sqlx::query("UPDATE accounts SET secret = $2 WHERE id = $1")
                            .bind(account.id)
                            .bind(new)
                            .execute(&mut *tx)
                            .await?;
                    }
                    sqlx::query(
                        "INSERT INTO meta (name, value) SELECT $2, value FROM meta WHERE name = $1
                         ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                    )
                    .bind(NAME)
                    .bind(BEFORE)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query("UPDATE meta SET value = $2 WHERE name = $1")
                        .bind(NAME)
                        .bind(&value)
                        .execute(&mut *tx)
                        .await?;
                    raise_mark(&mut tx, TIED_STEP).await?;
                    commit(tx, &committing).await?;
                    Ok(found.len())
                })
            })
            .await;
        match done {
            Err(_) if unanswered.load(Ordering::SeqCst) => Err(StoreError::CommitUnanswered),
            done => done,
        }
    }

    pub(in crate::store) async fn secrets_tied(&self) -> Result<bool, StoreError> {
        self.run(|conn| {
            Box::pin(async move {
                let oldest = oldest_compatible(conn).await?;
                Ok(oldest.is_some_and(|oldest| oldest >= TIED_STEP as usize))
            })
        })
        .await
    }
}
