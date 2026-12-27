//! The master key check value in `meta`.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::Sqlite;
use crate::store::StoreError;
use crate::store::master::NAME;

const SELECT: &str = "SELECT value FROM meta WHERE name = ?1";

impl Sqlite {
    pub(in crate::store) async fn master_check(&self) -> Result<Option<String>, StoreError> {
        self.run(|conn| {
            let found = conn.query_row(SELECT, params![NAME], |row| row.get(0));
            Ok(found.optional()?)
        })
        .await
    }

    pub(in crate::store) async fn keep_master_check(
        &self,
        value: String,
    ) -> Result<String, StoreError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO meta (name, value) VALUES (?1, ?2) ON CONFLICT (name) DO NOTHING",
                params![NAME, value],
            )?;
            let stored = tx.query_row(SELECT, params![NAME], |row| row.get(0))?;
            tx.commit()?;
            Ok(stored)
        })
        .await
    }

    pub(in crate::store) async fn replace_master_check(
        &self,
        value: String,
    ) -> Result<(), StoreError> {
        self.run(move |conn| {
            conn.execute(
                "UPDATE meta SET value = ?2
                 WHERE name = ?1 AND NOT EXISTS (SELECT 1 FROM accounts)",
                params![NAME, value],
            )?;
            Ok(())
        })
        .await
    }
}
