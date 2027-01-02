//! The SQL of the projects. A deleted one is kept, and no call changes it again.

use rusqlite::{Connection, OptionalExtension, Params, TransactionBehavior, params};

use super::{Sqlite, duplicate_or};
use crate::store::StoreError;
use crate::store::projects::{ProjectRow, ProjectSnapshot};

impl Sqlite {
    pub(in crate::store) async fn insert_project(
        &self,
        name: &str,
        providers: Option<String>,
        limits: Option<String>,
    ) -> Result<i64, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO projects (name, providers, limits) VALUES (?1, ?2, ?3)",
                params![name, providers, limits],
            )
            .map_err(|error| duplicate_or(error, StoreError::DuplicateProject))?;
            Ok(conn.last_insert_rowid())
        })
        .await
    }

    pub(in crate::store) async fn projects(&self) -> Result<Vec<ProjectRow>, StoreError> {
        self.run(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, name, providers, enabled, limits,
                     (SELECT COUNT(*) FROM gateway_keys k
                      WHERE k.project_id = projects.id AND k.deleted = 0),
                     uncounted_since, parallel
                 FROM projects WHERE deleted = 0 ORDER BY name",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(ProjectRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    providers: row.get(2).map_err(StoreError::from),
                    enabled: row.get(3)?,
                    limits: row.get(4).map_err(StoreError::from),
                    keys: row.get(5)?,
                    uncounted_since: row.get(6)?,
                    parallel: row.get(7)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(in crate::store) async fn save_project(
        &self,
        old: ProjectSnapshot,
        new: ProjectSnapshot,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            conn.execute(
                "UPDATE projects SET name=?5, providers=?6, limits=?7
                 WHERE id=?1 AND deleted=0 AND name=?2 AND providers IS ?3 AND limits IS ?4",
                params![
                    old.id,
                    old.name,
                    old.providers,
                    old.limits,
                    new.name,
                    new.providers,
                    new.limits
                ],
            )
            .map(|rows| rows == 1)
            .map_err(|error| duplicate_or(error, StoreError::DuplicateProject))
        })
        .await
    }

    /// Changes the name, and the provider list, when they are given. Returns
    /// the project's id, or `None` when there is no such project.
    pub(in crate::store) async fn update_project(
        &self,
        name: &str,
        new_name: Option<&str>,
        providers: Option<Option<String>>,
    ) -> Result<Option<i64>, StoreError> {
        let (name, new_name) = (name.to_string(), new_name.map(str::to_string));
        self.run(move |conn| {
            let replace = providers.is_some();
            changed_id(
                conn,
                "UPDATE projects SET name = COALESCE(?2, name),
                     providers = CASE WHEN ?3 THEN ?4 ELSE providers END
                 WHERE name = ?1 AND deleted = 0 RETURNING id",
                params![name, new_name, replace, providers.flatten()],
            )
            .map_err(|error| duplicate_or(error, StoreError::DuplicateProject))
        })
        .await
    }

    pub(in crate::store) async fn set_project_limits(
        &self,
        name: &str,
        limits: Option<String>,
    ) -> Result<Option<i64>, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            let sql = "UPDATE projects SET limits = ?2 WHERE name = ?1 AND deleted = 0
                 RETURNING id";
            Ok(changed_id(conn, sql, params![name, limits])?)
        })
        .await
    }

    pub(in crate::store) async fn set_project_enabled(
        &self,
        name: &str,
        enabled: bool,
        expected: Option<i64>,
    ) -> Result<Option<i64>, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            let sql = "UPDATE projects SET enabled = ?2 WHERE name = ?1 AND deleted = 0 AND (?3 IS NULL OR id=?3)
                 RETURNING id";
            Ok(changed_id(conn, sql, params![name, enabled, expected])?)
        })
        .await
    }

    pub(in crate::store) async fn delete_project(
        &self,
        name: &str,
        expected: Option<i64>,
    ) -> Result<i64, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            // Immediate, so no key can be put in it between the look and the change.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id: i64 = tx
                .query_row(
                    "SELECT id FROM projects WHERE name = ?1 AND deleted = 0 AND (?2 IS NULL OR id=?2)",
                    params![name,expected],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(StoreError::NoSuchProject)?;
            let in_use: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM gateway_keys
                 WHERE project_id = ?1 AND deleted = 0)",
                params![id],
                |row| row.get(0),
            )?;
            if in_use {
                return Err(StoreError::ProjectInUse);
            }
            // `#` is in no name that can be given, so this one is nobody else's.
            tx.execute(
                "UPDATE projects SET deleted = 1, enabled = 0, name = name || '#' || id
                 WHERE id = ?1",
                params![id],
            )?;
            tx.commit()?;
            Ok(id)
        })
        .await
    }
}

/// Runs an `UPDATE ... RETURNING id` of one row and gives that id, or `None`
/// when no row was changed. In a transaction of its own, because `query_row`
/// discards a failure of an autocommit.
fn changed_id(
    conn: &mut Connection,
    sql: &str,
    values: impl Params,
) -> rusqlite::Result<Option<i64>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id = tx.query_row(sql, values, |row| row.get(0)).optional()?;
    tx.commit()?;
    Ok(id)
}
