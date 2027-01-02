//! The SQL of the gateway keys.

use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

use super::errors::duplicate_or;
use super::schema::{TIMES_STEP, raise_mark};
use super::{Postgres, begin};
use crate::store::keys::{
    FoundRow, KeyForm, KeyRow, NewRow, check_within, checked_list, stored_providers,
};
use crate::store::ledger::millis;
use crate::store::{KeyChange, StoreError};

impl Postgres {
    pub(in crate::store) async fn insert_key(&self, new: NewRow) -> Result<i64, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                let (project_id, allowed) = shared_project(&mut tx, &new.project).await?;
                if new.expected.is_some_and(|id| id != project_id) {
                    return Err(StoreError::NoSuchProject);
                }
                check_within(new.providers.as_deref(), allowed)?;
                let list = stored_providers(new.providers.as_deref())?;
                let id = sqlx::query_scalar(
                    "INSERT INTO gateway_keys (label, hash, providers, limits, project_id,
                         created_at, expires_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
                )
                .bind(new.label)
                .bind(new.hash.as_slice())
                .bind(list)
                .bind(new.limits)
                .bind(project_id)
                .bind(new.created_at)
                .bind(new.expires_at)
                .fetch_one(&mut *tx)
                .await
                .map_err(|error| duplicate_or(error, StoreError::DuplicateLabel))?;
                if new.expires_at.is_some() {
                    raise_mark(&mut tx, TIMES_STEP).await?;
                }
                tx.commit().await?;
                Ok(id)
            })
        })
        .await
    }

    /// The project's row is locked before the key's, here as everywhere, so
    /// that calls cannot deadlock.
    pub(in crate::store) async fn edit_key(
        &self,
        id: i64,
        change: KeyChange,
        form: Option<KeyForm>,
    ) -> Result<(), StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                // Again when another call moved the key between the look for
                // its project and the lock on the key.
                while !edit_once(conn, id, &change, form.as_ref()).await? {}
                Ok(())
            })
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
            Box::pin(async move {
                let done =
                    sqlx::query("UPDATE gateway_keys SET hash = $2 WHERE id = $1 AND NOT deleted")
                        .bind(id)
                        .bind(hash.as_slice())
                        .execute(conn)
                        .await?;
                Ok(done.rows_affected() > 0)
            })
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
            Box::pin(async move {
                // `#` is in no label that can be given, so this one is nobody
                // else's.
                let done = sqlx::query(
                    "UPDATE gateway_keys SET deleted = TRUE, enabled = FALSE, hash = $2,
                         label = label || '#' || id
                     WHERE id = $1 AND NOT deleted",
                )
                .bind(id)
                .bind(hash.as_slice())
                .execute(conn)
                .await?;
                Ok(done.rows_affected() > 0)
            })
        })
        .await
    }

    /// The key with that hash, if it is not deleted, and its project.
    pub(in crate::store) async fn key_by_hash(
        &self,
        hash: [u8; 32],
    ) -> Result<Option<FoundRow>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let found = sqlx::query(
                    "SELECT k.id, k.label, p.name, k.providers, k.enabled, k.limits,
                         k.uncounted_since, k.created_at, k.expires_at, k.parallel,
                         p.id, p.providers, p.enabled, p.limits, p.uncounted_since,
                         p.parallel
                     FROM gateway_keys k JOIN projects p ON p.id = k.project_id
                     WHERE k.hash = $1 AND NOT k.deleted AND NOT p.deleted",
                )
                .bind(hash.as_slice())
                .fetch_optional(conn)
                .await?;
                found.map(|row| found_row(&row)).transpose()
            })
        })
        .await
    }

    /// The keys that are not deleted.
    pub(in crate::store) async fn keys(&self) -> Result<Vec<KeyRow>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "SELECT k.id, k.label, p.name, k.providers, k.enabled, k.limits,
                         k.uncounted_since, k.created_at, k.expires_at, k.parallel, p.id
                     FROM gateway_keys k JOIN projects p ON p.id = k.project_id
                     WHERE NOT k.deleted ORDER BY k.id";
                let rows = sqlx::query(sql).fetch_all(conn).await?;
                rows.iter().map(key_row).collect()
            })
        })
        .await
    }

    /// Each key that is not deleted with the time of its latest ledger row, if
    /// it has any. One look into `ledger_by_key` for each.
    pub(in crate::store) async fn last_used(&self) -> Result<Vec<(i64, Option<i64>)>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "SELECT k.id, (SELECT MAX(l.at) FROM ledger l WHERE l.key_id = k.id)
                     FROM gateway_keys k WHERE NOT k.deleted";
                let rows = sqlx::query(sql).fetch_all(conn).await?;
                rows.iter()
                    .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
                    .collect()
            })
        })
        .await
    }

    /// The project of each of these keys, as it is now; a key that is not
    /// there is left out.
    pub(in crate::store) async fn key_projects(
        &self,
        ids: Vec<i64>,
    ) -> Result<Vec<(i64, i64)>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let rows =
                    sqlx::query("SELECT id, project_id FROM gateway_keys WHERE id = ANY($1)")
                        .bind(ids)
                        .fetch_all(conn)
                        .await?;
                rows.iter()
                    .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
                    .collect()
            })
        })
        .await
    }

    pub(in crate::store) async fn set_key_enabled(
        &self,
        id: i64,
        enabled: bool,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let done = sqlx::query(
                    "UPDATE gateway_keys SET enabled = $2 WHERE id = $1 AND NOT deleted",
                )
                .bind(id)
                .bind(enabled)
                .execute(conn)
                .await?;
                Ok(done.rows_affected() > 0)
            })
        })
        .await
    }

    pub(in crate::store) async fn set_key_limits(
        &self,
        id: i64,
        limits: Option<String>,
    ) -> Result<bool, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let done = sqlx::query(
                    "UPDATE gateway_keys SET limits = $2 WHERE id = $1 AND NOT deleted",
                )
                .bind(id)
                .bind(limits)
                .execute(conn)
                .await?;
                Ok(done.rows_affected() > 0)
            })
        })
        .await
    }

    pub(in crate::store) async fn key_limits(&self, id: i64) -> Result<Option<String>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let stored: Option<Option<String>> = sqlx::query_scalar(
                    "SELECT limits FROM gateway_keys WHERE id = $1 AND NOT deleted",
                )
                .bind(id)
                .fetch_optional(conn)
                .await?;
                Ok(stored.flatten())
            })
        })
        .await
    }
}

fn key_row(row: &PgRow) -> Result<KeyRow, StoreError> {
    Ok(KeyRow {
        project_id: row.try_get(10)?,
        id: row.try_get(0)?,
        label: row.try_get(1)?,
        project: row.try_get(2)?,
        providers: row.try_get(3).map_err(StoreError::from),
        enabled: row.try_get(4)?,
        limits: row.try_get(5).map_err(StoreError::from),
        uncounted_since: row.try_get(6)?,
        created_at: row.try_get(7)?,
        expires_at: row.try_get(8)?,
        parallel: row.try_get(9)?,
    })
}

fn found_row(row: &PgRow) -> Result<FoundRow, StoreError> {
    Ok(FoundRow {
        key: key_row(row)?,
        project_id: row.try_get(10)?,
        project_providers: row.try_get(11)?,
        project_enabled: row.try_get(12)?,
        project_limits: row.try_get(13).map_err(StoreError::from),
        project_uncounted_since: row.try_get(14)?,
        project_parallel: row.try_get(15)?,
    })
}

/// The id and stored provider list of the project of that name, its row held
/// `FOR SHARE` to the end of the transaction, which keeps it from being deleted
/// or changed meanwhile.
async fn shared_project(
    conn: &mut PgConnection,
    name: &str,
) -> Result<(i64, Option<String>), StoreError> {
    let row =
        sqlx::query("SELECT id, providers FROM projects WHERE name = $1 AND NOT deleted FOR SHARE")
            .bind(name)
            .fetch_optional(conn)
            .await?
            .ok_or(StoreError::NoSuchProject)?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

/// One transaction of `edit_key`. False, with nothing changed, when the key was
/// no longer in the project that had been locked for it.
async fn edit_once(
    conn: &mut PgConnection,
    id: i64,
    change: &KeyChange,
    form: Option<&KeyForm>,
) -> Result<bool, StoreError> {
    let mut tx = begin(conn).await?;
    let (project_id, allowed) = match &change.project {
        Some(name) => shared_project(&mut tx, name).await?,
        None => {
            let kept: i64 = sqlx::query_scalar(
                "SELECT project_id FROM gateway_keys WHERE id = $1 AND NOT deleted",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(StoreError::NoSuchKey)?;
            let sql = "SELECT providers FROM projects WHERE id = $1 FOR SHARE";
            let allowed = sqlx::query_scalar(sql).bind(kept).fetch_one(&mut *tx);
            (kept, allowed.await?)
        }
    };
    let key = sqlx::query(
        "SELECT project_id, providers, label, limits, expires_at FROM gateway_keys
         WHERE id = $1 AND NOT deleted FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(StoreError::NoSuchKey)?;
    if change.project.is_none() && key.try_get::<i64, _>(0)? != project_id {
        tx.rollback().await?;
        return Ok(false);
    }
    let stored = key.try_get(1).map_err(StoreError::from);
    if let Some(form) = form
        && (project_id != form.destination
            || key.try_get::<i64, _>(0)? != form.old.project_id
            || key.try_get::<String, _>(2)? != form.old.label
            || stored.as_ref().ok() != Some(&form.old.providers)
            || key.try_get::<Option<String>, _>(3)? != form.old.limits
            || key.try_get::<Option<i64>, _>(4)? != form.old.expires_at)
    {
        return Err(StoreError::KeyChanged);
    }
    let list = checked_list(change, stored, allowed)?;
    let replace = list.is_some();
    let expires = change.expires.flatten().map(millis);
    let written = sqlx::query(
        "UPDATE gateway_keys SET label = COALESCE($2, label), project_id = $3,
             providers = CASE WHEN $4 THEN $5 ELSE providers END,
             expires_at = CASE WHEN $6 THEN $7 ELSE expires_at END
         WHERE id = $1 AND NOT deleted",
    )
    .bind(id)
    .bind(change.label.as_deref())
    .bind(project_id)
    .bind(replace)
    .bind(list.flatten())
    .bind(change.expires.is_some())
    .bind(expires)
    .execute(&mut *tx)
    .await
    .map_err(|error| duplicate_or(error, StoreError::DuplicateLabel))?;
    if written.rows_affected() != 1 {
        return Err(StoreError::KeyChanged);
    }
    if let Some(limits) = form.and_then(|f| f.limits.as_ref()) {
        let written = sqlx::query("UPDATE gateway_keys SET limits=$2 WHERE id=$1")
            .bind(id)
            .bind(limits)
            .execute(&mut *tx)
            .await?;
        if written.rows_affected() != 1 {
            return Err(StoreError::KeyChanged);
        }
    }
    if expires.is_some() {
        raise_mark(&mut tx, TIMES_STEP).await?;
    }
    tx.commit().await?;
    Ok(true)
}
