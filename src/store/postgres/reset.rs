//! The reset of the master key.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::{Row, Transaction};

use super::accounts::account;
use super::errors::server_left;
use super::{Postgres, begin};
use crate::store::master::{BEFORE, NAME};
use crate::store::reset::{Cleared, Judged, Reset};
use crate::store::{Account, StoreError};

impl Postgres {
    /// The check value's row is locked first, as `add` and `replace` lock it
    /// before they write an account, and then the accounts as a whole, against
    /// `order`, `enable` and `disable`, which do not lock it. None of those
    /// holds an account while it waits for that row, so none can deadlock.
    pub(in crate::store) async fn reset_master_key(
        &self,
        value: String,
        judged: Judged,
        reason: &str,
        opens: impl Fn(&Account, &[u8]) -> bool + Send + 'static,
    ) -> Result<Reset, StoreError> {
        let reason = reason.to_string();
        // Set while a commit is under way, and left so if nothing answers it.
        let unanswered = Arc::new(AtomicBool::new(false));
        let committing = unanswered.clone();
        let done = self
            .run(move |conn| {
                Box::pin(async move {
                    let mut tx = begin(conn).await?;
                    if judged.found_none() {
                        // The new row is locked until the commit; one stored
                        // meanwhile stays.
                        let done = sqlx::query(
                            "INSERT INTO meta (name, value) VALUES ($1, $2)
                         ON CONFLICT (name) DO NOTHING",
                        )
                        .bind(NAME)
                        .bind(&value)
                        .execute(&mut *tx)
                        .await?;
                        if done.rows_affected() == 0 {
                            return Err(StoreError::MasterKeyChanged);
                        }
                    } else {
                        let sql = "SELECT value FROM meta WHERE name = $1 FOR UPDATE";
                        let stored = sqlx::query_scalar(sql).bind(NAME);
                        judged.still(stored.fetch_optional(&mut *tx).await?)?;
                        sqlx::query("UPDATE meta SET value = $2 WHERE name = $1")
                            .bind(NAME)
                            .bind(&value)
                            .execute(&mut *tx)
                            .await?;
                    }
                    // Readers go on; the gateways that run keep serving keys.
                    sqlx::query("LOCK TABLE accounts IN EXCLUSIVE MODE")
                        .execute(&mut *tx)
                        .await?;
                    let found = sqlx::query(
                    "SELECT id, provider, name, kind, position, enabled, disabled_reason, secret
                     FROM accounts WHERE deleted = FALSE ORDER BY provider, position FOR UPDATE",
                )
                .fetch_all(&mut *tx)
                .await?;
                    let (mut cleared, mut kept) = (Vec::new(), 0);
                    for row in found {
                        let sealed: Vec<u8> = row.try_get(7)?;
                        let account = account(&row)?;
                        let had_secret = !sealed.is_empty();
                        if had_secret && opens(&account, &sealed) {
                            kept += 1;
                            continue;
                        }
                        sqlx::query(
                            "UPDATE accounts SET secret = ''::bytea, enabled = FALSE,
                         disabled_reason = $2 WHERE id = $1",
                        )
                        .bind(account.id)
                        .bind(&reason)
                        .execute(&mut *tx)
                        .await?;
                        cleared.push(Cleared {
                            account,
                            had_secret,
                        });
                    }
                    sqlx::query("DELETE FROM meta WHERE name = $1")
                        .bind(BEFORE)
                        .execute(&mut *tx)
                        .await?;
                    commit(tx, &committing).await?;
                    Ok(Reset { cleared, kept })
                })
            })
            .await;
        match done {
            Err(_) if unanswered.load(Ordering::SeqCst) => Err(StoreError::CommitUnanswered),
            done => done,
        }
    }
}

/// Commits. `unanswered` is set while that is under way, and left so if nothing
/// answers it: then the change may have been made.
pub(super) async fn commit(
    tx: Transaction<'_, sqlx::Postgres>,
    unanswered: &AtomicBool,
) -> Result<(), StoreError> {
    unanswered.store(true, Ordering::SeqCst);
    let committed = tx.commit().await;
    // A server that is leaving may say so about a commit it made.
    let answered = committed
        .as_ref()
        .err()
        .is_none_or(|error| error.as_database_error().is_some() && !server_left(error));
    unanswered.store(!answered, Ordering::SeqCst);
    Ok(committed?)
}
