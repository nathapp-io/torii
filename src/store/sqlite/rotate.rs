//! The rotation of the master key.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::accounts::account;
use super::schema::{TIED_STEP, oldest_compatible, raise_mark};
use super::{Sqlite, check};
use crate::store::master::{BEFORE, NAME};
use crate::store::reset::Judged;
use crate::store::{Account, StoreError};

impl Sqlite {
    pub(in crate::store) async fn rotate_master_key(
        &self,
        value: String,
        judged: Judged,
        reseal: impl Fn(&Account, &[u8]) -> Option<Vec<u8>> + Send + 'static,
    ) -> Result<usize, StoreError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let stored = tx.query_row(check::SELECT, params![NAME], |row| row.get(0));
            judged.still(stored.optional()?)?;
            let found = {
                let mut statement = tx.prepare(
                    "SELECT id, provider, name, kind, position, enabled, disabled_reason, secret
                     FROM accounts WHERE length(secret) > 0",
                )?;
                let rows = statement
                    .query_map([], |row| Ok((account(row)?, row.get::<_, Vec<u8>>(7)?)))?;
                rows.collect::<Result<Vec<_>, _>>()?
            };
            for (account, sealed) in &found {
                let new = reseal(account, sealed).ok_or(StoreError::SecretUnopened(account.id))?;
                tx.execute(
                    "UPDATE accounts SET secret = ?2 WHERE id = ?1",
                    params![account.id, new],
                )?;
            }
            tx.execute(
                "INSERT INTO meta (name, value) SELECT ?2, value FROM meta WHERE name = ?1
                 ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                params![NAME, BEFORE],
            )?;
            tx.execute(
                "UPDATE meta SET value = ?2 WHERE name = ?1",
                params![NAME, value],
            )?;
            raise_mark(&tx, TIED_STEP)?;
            tx.commit()?;
            Ok(found.len())
        })
        .await
    }

    pub(in crate::store) async fn secrets_tied(&self) -> Result<bool, StoreError> {
        self.run(|conn| Ok(oldest_compatible(conn)?.is_some_and(|oldest| oldest >= TIED_STEP)))
            .await
    }
}
