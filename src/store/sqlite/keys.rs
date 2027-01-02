//! The SQL of the gateway keys.

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::schema::{TIMES_STEP, raise_mark};
use super::{Sqlite, duplicate_or};
use crate::store::keys::{
    FoundRow, KeyForm, KeyRow, NewRow, check_within, checked_list, stored_providers,
};
use crate::store::ledger::millis;
use crate::store::{KeyChange, StoreError};

impl Sqlite {
    pub(in crate::store) async fn insert_key(&self, new: NewRow) -> Result<i64, StoreError> {
        self.run(move |conn| {
            // Immediate, so the project stays as it was looked at.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (project_id, allowed) = project_named(&tx, &new.project)?;
            if new.expected.is_some_and(|id| id != project_id) {
                return Err(StoreError::NoSuchProject);
            }
            check_within(new.providers.as_deref(), allowed)?;
            let list = stored_providers(new.providers.as_deref())?;
            tx.execute(
                "INSERT INTO gateway_keys (label, hash, providers, limits, project_id,
                     created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    new.label,
                    new.hash,
                    list,
                    new.limits,
                    project_id,
                    new.created_at,
                    new.expires_at
                ],
            )
            .map_err(|error| duplicate_or(error, StoreError::DuplicateLabel))?;
            let id = tx.last_insert_rowid();
            if new.expires_at.is_some() {
                raise_mark(&tx, TIMES_STEP)?;
            }
            tx.commit()?;
            Ok(id)
        })
        .await
    }

    pub(in crate::store) async fn edit_key(
        &self,
        id: i64,
        change: KeyChange,
        form: Option<KeyForm>,
    ) -> Result<(), StoreError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let named = change.project.as_deref();
            let named = named.map(|name| project_named(&tx, name)).transpose()?;
            let (kept, stored, matches) = tx
                .query_row(
                    "SELECT project_id, providers, label, limits, expires_at FROM gateway_keys
                     WHERE id = ?1 AND deleted = 0",
                    params![id],
                    |row| {
                        let stored = row.get(1).map_err(StoreError::from);
                        let kept = row.get::<_, i64>(0)?;
                        let matches = match &form {
                            None => true,
                            Some(form) => {
                                kept == form.old.project_id
                                    && row.get::<_, String>(2)? == form.old.label
                                    && stored.as_ref().ok() == Some(&form.old.providers)
                                    && row.get::<_, Option<String>>(3)? == form.old.limits
                                    && row.get::<_, Option<i64>>(4)? == form.old.expires_at
                            }
                        };
                        Ok((kept, stored, matches))
                    },
                )
                .optional()?
                .ok_or(StoreError::NoSuchKey)?;
            let (project_id, allowed) = match named {
                Some(named) => named,
                None => {
                    let sql = "SELECT providers FROM projects WHERE id = ?1";
                    (kept, tx.query_row(sql, params![kept], |row| row.get(0))?)
                }
            };
            if !matches || form.as_ref().is_some_and(|f| f.destination != project_id) {
                return Err(StoreError::KeyChanged);
            }
            let list = checked_list(&change, stored, allowed)?;
            let replace = list.is_some();
            let expires = change.expires.flatten().map(millis);
            let written = tx
                .execute(
                    "UPDATE gateway_keys SET label = COALESCE(?2, label), project_id = ?3,
                     providers = CASE WHEN ?4 THEN ?5 ELSE providers END,
                     expires_at = CASE WHEN ?6 THEN ?7 ELSE expires_at END
                 WHERE id = ?1",
                    params![
                        id,
                        change.label,
                        project_id,
                        replace,
                        list.flatten(),
                        change.expires.is_some(),
                        expires
                    ],
                )
                .map_err(|error| duplicate_or(error, StoreError::DuplicateLabel))?;
            if written != 1 {
                return Err(StoreError::KeyChanged);
            }
            if let Some(limits) = form.and_then(|f| f.limits) {
                let written = tx.execute(
                    "UPDATE gateway_keys SET limits=?2 WHERE id=?1",
                    params![id, limits],
                )?;
                if written != 1 {
                    return Err(StoreError::KeyChanged);
                }
            }
            if expires.is_some() {
                raise_mark(&tx, TIMES_STEP)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Returns false when there is no such key.
    pub(in crate::store) async fn set_key_hash(
        &self,
        id: i64,
        hash: [u8; 32],
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE gateway_keys SET hash = ?2 WHERE id = ?1 AND deleted = 0",
                params![id, hash],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Returns false when there is no such key.
    pub(in crate::store) async fn delete_key(
        &self,
        id: i64,
        hash: [u8; 32],
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            // `#` is in no label that can be given, so this one is nobody
            // else's.
            let changed = conn.execute(
                "UPDATE gateway_keys SET deleted = 1, enabled = 0, hash = ?2,
                     label = label || '#' || id
                 WHERE id = ?1 AND deleted = 0",
                params![id, hash],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// The key with that hash, if it is not deleted, and its project.
    pub(in crate::store) async fn key_by_hash(
        &self,
        hash: [u8; 32],
    ) -> Result<Option<FoundRow>, StoreError> {
        self.run(move |conn| {
            let found = conn
                .query_row(
                    "SELECT k.id, k.label, p.name, k.providers, k.enabled, k.limits,
                         k.uncounted_since, k.created_at, k.expires_at, k.parallel,
                         p.id, p.providers, p.enabled, p.limits, p.uncounted_since,
                         p.parallel
                     FROM gateway_keys k JOIN projects p ON p.id = k.project_id
                     WHERE k.hash = ?1 AND k.deleted = 0 AND p.deleted = 0",
                    params![hash],
                    |row| {
                        Ok(FoundRow {
                            key: key_row(row)?,
                            project_id: row.get(10)?,
                            project_providers: row.get(11)?,
                            project_enabled: row.get(12)?,
                            project_limits: row.get(13).map_err(StoreError::from),
                            project_uncounted_since: row.get(14)?,
                            project_parallel: row.get(15)?,
                        })
                    },
                )
                .optional()?;
            Ok(found)
        })
        .await
    }

    /// The keys that are not deleted.
    pub(in crate::store) async fn keys(&self) -> Result<Vec<KeyRow>, StoreError> {
        self.run(|conn| {
            let mut statement = conn.prepare(
                "SELECT k.id, k.label, p.name, k.providers, k.enabled, k.limits,
                     k.uncounted_since, k.created_at, k.expires_at, k.parallel, p.id
                 FROM gateway_keys k JOIN projects p ON p.id = k.project_id
                 WHERE k.deleted = 0 ORDER BY k.id",
            )?;
            let rows = statement.query_map([], key_row)?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    /// Each key that is not deleted with the time of its latest ledger row, if
    /// it has any. One look into `ledger_by_key` for each.
    pub(in crate::store) async fn last_used(&self) -> Result<Vec<(i64, Option<i64>)>, StoreError> {
        self.run(|conn| {
            let mut statement = conn.prepare(
                "SELECT k.id, (SELECT MAX(l.at) FROM ledger l WHERE l.key_id = k.id)
                 FROM gateway_keys k WHERE k.deleted = 0",
            )?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    /// The project of each of these keys, as it is now; a key that is not
    /// there is left out.
    pub(in crate::store) async fn key_projects(
        &self,
        ids: Vec<i64>,
    ) -> Result<Vec<(i64, i64)>, StoreError> {
        let ids = serde_json::to_string(&ids)?;
        self.run(move |conn| {
            let mut statement = conn.prepare(
                "SELECT id, project_id FROM gateway_keys
                 WHERE id IN (SELECT value FROM json_each(?1))",
            )?;
            let rows = statement.query_map([ids], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(in crate::store) async fn set_key_enabled(
        &self,
        id: i64,
        enabled: bool,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE gateway_keys SET enabled = ?2 WHERE id = ?1 AND deleted = 0",
                params![id, enabled],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub(in crate::store) async fn set_key_limits(
        &self,
        id: i64,
        limits: Option<String>,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE gateway_keys SET limits = ?2 WHERE id = ?1 AND deleted = 0",
                params![id, limits],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    pub(in crate::store) async fn key_limits(&self, id: i64) -> Result<Option<String>, StoreError> {
        self.run(move |conn| {
            let stored: Option<Option<String>> = conn
                .query_row(
                    "SELECT limits FROM gateway_keys WHERE id = ?1 AND deleted = 0",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(stored.flatten())
        })
        .await
    }
}

fn key_row(row: &Row<'_>) -> rusqlite::Result<KeyRow> {
    Ok(KeyRow {
        project_id: row.get(10)?,
        id: row.get(0)?,
        label: row.get(1)?,
        project: row.get(2)?,
        providers: row.get(3).map_err(StoreError::from),
        enabled: row.get(4)?,
        limits: row.get(5).map_err(StoreError::from),
        uncounted_since: row.get(6)?,
        created_at: row.get(7)?,
        expires_at: row.get(8)?,
        parallel: row.get(9)?,
    })
}

/// The id and stored provider list of the project of that name.
fn project_named(conn: &Connection, name: &str) -> Result<(i64, Option<String>), StoreError> {
    conn.query_row(
        "SELECT id, providers FROM projects WHERE name = ?1 AND deleted = 0",
        params![name],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .ok_or(StoreError::NoSuchProject)
}
