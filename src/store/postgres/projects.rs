//! The SQL of the projects. A deleted one is kept, and no call changes it again.

use sqlx::Row;

use super::errors::duplicate_or;
use super::{Postgres, begin};
use crate::store::StoreError;
use crate::store::projects::{ProjectRow, ProjectSnapshot};

impl Postgres {
    pub(in crate::store) async fn insert_project(
        &self,
        name: &str,
        providers: Option<String>,
        limits: Option<String>,
    ) -> Result<i64, StoreError> {
        let name = name.to_string();
        self.run(move |conn| {
            Box::pin(async move {
                sqlx::query_scalar(
                    "INSERT INTO projects (name, providers, limits)
                     VALUES ($1, $2, $3) RETURNING id",
                )
                .bind(name)
                .bind(providers)
                .bind(limits)
                .fetch_one(conn)
                .await
                .map_err(|error| duplicate_or(error, StoreError::DuplicateProject))
            })
        })
        .await
    }

    pub(in crate::store) async fn projects(&self) -> Result<Vec<ProjectRow>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let rows = sqlx::query(
                    "SELECT id, name, providers, enabled, limits,
                         (SELECT COUNT(*) FROM gateway_keys k
                          WHERE k.project_id = projects.id AND NOT k.deleted),
                         uncounted_since, parallel
                     FROM projects WHERE NOT deleted ORDER BY name",
                )
                .fetch_all(conn)
                .await?;
                rows.iter()
                    .map(|row| {
                        Ok(ProjectRow {
                            id: row.try_get(0)?,
                            name: row.try_get(1)?,
                            providers: row.try_get(2).map_err(StoreError::from),
                            enabled: row.try_get(3)?,
                            limits: row.try_get(4).map_err(StoreError::from),
                            keys: row.try_get(5)?,
                            uncounted_since: row.try_get(6)?,
                            parallel: row.try_get(7)?,
                        })
                    })
                    .collect()
            })
        })
        .await
    }

    pub(in crate::store) async fn save_project(
        &self,
        old: ProjectSnapshot,
        new: ProjectSnapshot,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE projects SET name=$5, providers=$6, limits=$7
                     WHERE id=$1 AND NOT deleted AND name=$2
                     AND providers IS NOT DISTINCT FROM $3 AND limits IS NOT DISTINCT FROM $4",
                )
                .bind(old.id)
                .bind(old.name)
                .bind(old.providers)
                .bind(old.limits)
                .bind(new.name)
                .bind(new.providers)
                .bind(new.limits)
                .execute(conn)
                .await
                .map(|result| result.rows_affected() == 1)
                .map_err(|error| duplicate_or(error, StoreError::DuplicateProject))
            })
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
            Box::pin(async move {
                let replace = providers.is_some();
                let id = sqlx::query_scalar(
                    "UPDATE projects SET name = COALESCE($2, name),
                         providers = CASE WHEN $3 THEN $4 ELSE providers END
                     WHERE name = $1 AND NOT deleted RETURNING id",
                )
                .bind(name)
                .bind(new_name)
                .bind(replace)
                .bind(providers.flatten())
                .fetch_optional(conn)
                .await
                .map_err(|error| duplicate_or(error, StoreError::DuplicateProject))?;
                Ok(id)
            })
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
            Box::pin(async move {
                let id = sqlx::query_scalar(
                    "UPDATE projects SET limits = $2 WHERE name = $1 AND NOT deleted
                     RETURNING id",
                )
                .bind(name)
                .bind(limits)
                .fetch_optional(conn)
                .await?;
                Ok(id)
            })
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
            Box::pin(async move {
                let id = sqlx::query_scalar(
                    "UPDATE projects SET enabled = $2 WHERE name = $1 AND NOT deleted
                     AND ($3::bigint IS NULL OR id=$3)
                     RETURNING id",
                )
                .bind(name)
                .bind(enabled)
                .bind(expected)
                .fetch_optional(conn)
                .await?;
                Ok(id)
            })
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
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                // Waits for every call that is putting a key in it, each of
                // which holds the row `FOR SHARE`; the look after it sees
                // their keys.
                let id: i64 = sqlx::query_scalar(
                    "SELECT id FROM projects WHERE name = $1 AND NOT deleted
                     AND ($2::bigint IS NULL OR id=$2) FOR UPDATE",
                )
                .bind(name)
                .bind(expected)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(StoreError::NoSuchProject)?;
                let in_use: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM gateway_keys
                     WHERE project_id = $1 AND NOT deleted)",
                )
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
                if in_use {
                    return Err(StoreError::ProjectInUse);
                }
                // `#` is in no name that can be given, so this one is nobody
                // else's.
                sqlx::query(
                    "UPDATE projects SET deleted = TRUE, enabled = FALSE,
                         name = name || '#' || id
                     WHERE id = $1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(id)
            })
        })
        .await
    }
}
