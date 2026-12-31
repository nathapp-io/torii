//! The SQL of the caps that keys and projects have of their own.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::Sqlite;
use super::schema::{TIMES_STEP, raise_mark};
use crate::store::StoreError;

impl Sqlite {
    /// Returns false when there is no such key.
    pub(in crate::store) async fn set_key_parallel(
        &self,
        id: i64,
        cap: Option<i64>,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            // Immediate, so the mark is raised with the cap or not at all.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE gateway_keys SET parallel = ?2 WHERE id = ?1 AND deleted = 0",
                params![id, cap],
            )?;
            if changed > 0 && cap.is_some() {
                raise_mark(&tx, TIMES_STEP)?;
            }
            tx.commit()?;
            Ok(changed > 0)
        })
        .await
    }

    /// The project's id, or `None` when there is no such project.
    pub(in crate::store) async fn set_project_parallel(
        &self,
        name: &str,
        cap: Option<i64>,
    ) -> Result<Option<i64>, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sql = "UPDATE projects SET parallel = ?2 WHERE name = ?1 AND deleted = 0
                 RETURNING id";
            let id = tx
                .query_row(sql, params![name, cap], |row| row.get(0))
                .optional()?;
            if id.is_some() && cap.is_some() {
                raise_mark(&tx, TIMES_STEP)?;
            }
            tx.commit()?;
            Ok(id)
        })
        .await
    }
}
