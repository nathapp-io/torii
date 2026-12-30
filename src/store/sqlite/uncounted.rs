//! The SQL of the setting that stops a key's uncounted requests.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::Sqlite;
use crate::store::StoreError;

/// The step that added the setting. A version from before it would let a
/// stopped key go on, so a database in which the setting is set may not be used
/// by one.
const STEP: i64 = 8;

impl Sqlite {
    /// Returns false when there is no such key, or it is deleted.
    pub(in crate::store) async fn set_key_uncounted(
        &self,
        id: i64,
        since: Option<i64>,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            // Immediate, so the mark is raised with the setting or not at all.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE gateway_keys SET uncounted_since = ?2 WHERE id = ?1 AND deleted = 0",
                params![id, since],
            )?;
            if changed > 0 && since.is_some() {
                raise_mark(&tx)?;
            }
            tx.commit()?;
            Ok(changed > 0)
        })
        .await
    }

    /// The project's id, or `None` when there is no such project.
    pub(in crate::store) async fn set_project_uncounted(
        &self,
        name: &str,
        since: Option<i64>,
    ) -> Result<Option<i64>, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sql = "UPDATE projects SET uncounted_since = ?2 WHERE name = ?1 AND deleted = 0
                 RETURNING id";
            let id = tx
                .query_row(sql, params![name, since], |row| row.get(0))
                .optional()?;
            if id.is_some() && since.is_some() {
                raise_mark(&tx)?;
            }
            tx.commit()?;
            Ok(id)
        })
        .await
    }
}

/// Raises the mark to the number of the step that added the setting, when it
/// is lower: nothing is lowered, and a mark that cannot be read is left as it
/// is, as no build uses a database whose mark it cannot read.
fn raise_mark(conn: &Connection) -> Result<(), StoreError> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE name = 'oldest_compatible'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let value = stored.as_deref().and_then(|text| text.parse::<i64>().ok());
    if !value.is_some_and(|value| value < STEP) {
        return Ok(());
    }
    conn.execute(
        "UPDATE meta SET value = ?1 WHERE name = 'oldest_compatible'",
        params![STEP.to_string()],
    )?;
    Ok(())
}
