//! Gateway keys. Only the SHA-256 of a key is stored.

use std::collections::HashMap;
use std::time::SystemTime;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use super::ledger::millis;
use super::uncounted::time;
use super::{Backend, DEFAULT_PROJECT, Providers, Store, StoreError};
use crate::limits::{self, LimitRule};

const KEY_PREFIX: &str = "torii_";
const KEY_RANDOM_BYTES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayKey {
    pub id: i64,
    pub label: String,
    /// The name of the project the key belongs to.
    pub project: String,
    /// Providers this key may use; `None` allows all of them.
    pub providers: Option<Vec<String>>,
    pub enabled: bool,
}

/// What `edit_key` changes; what is `None` stays.
#[derive(Clone, Debug, Default)]
pub struct KeyChange {
    pub label: Option<String>,
    pub project: Option<String>,
    pub providers: Option<Providers>,
    /// Until when the key works; the inner `None` is for ever.
    pub expires: Option<Option<SystemTime>>,
}

/// When a new key was made, and until when it works: for ever when that is
/// `None`.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyTimes {
    pub created: Option<SystemTime>,
    pub expires: Option<SystemTime>,
}

/// The project of a found key.
pub struct FoundProject {
    pub id: i64,
    /// Providers its keys may use; `None` allows all of them.
    pub providers: Option<Vec<String>>,
    pub enabled: bool,
    /// As `FoundKey::limits`.
    pub limits: Result<Vec<LimitRule>, StoreError>,
    /// As `FoundKey::uncounted_since`.
    pub uncounted_since: Option<SystemTime>,
    /// As `FoundKey::parallel`.
    pub parallel: Option<u32>,
}

pub struct FoundKey {
    pub key: GatewayKey,
    /// An unreadable stored list is an error here, never an absence of limits.
    pub limits: Result<Vec<LimitRule>, StoreError>,
    /// The time from which a request of the key that is not counted stops it;
    /// `None` allows them all.
    pub uncounted_since: Option<SystemTime>,
    /// From this time on the key does not work.
    pub expires_at: Option<SystemTime>,
    /// A cap of its own on requests under way, in place of the config's.
    pub parallel: Option<u32>,
    pub project: FoundProject,
}

/// A key as a backend holds it, its provider list still text.
pub(super) struct KeyRow {
    pub project_id: i64,
    pub id: i64,
    pub label: String,
    pub project: String,
    pub providers: Result<Option<String>, StoreError>,
    pub enabled: bool,
    pub limits: Result<Option<String>, StoreError>,
    /// Milliseconds since 1970, as the store keeps them.
    pub uncounted_since: Option<i64>,
    pub created_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub parallel: Option<i64>,
}

/// Editable values as read, including any malformed JSON to be repaired.
#[derive(Debug, Clone)]
pub(crate) struct KeySnapshot {
    pub id: i64,
    pub label: String,
    pub project_id: i64,
    pub providers: Option<String>,
    pub limits: Option<String>,
    pub expires_at: Option<i64>,
}

/// The precondition and optional limits of a whole-form save.
pub(super) struct KeyForm {
    pub old: KeySnapshot,
    pub destination: i64,
    pub limits: Option<Option<String>>,
}

/// A key to store.
pub(super) struct NewRow {
    pub expected: Option<i64>,
    pub project: String,
    pub label: String,
    pub hash: [u8; 32],
    pub providers: Option<Vec<String>>,
    pub limits: Option<String>,
    pub created_at: Option<i64>,
    pub expires_at: Option<i64>,
}

/// A stored cap. One that is no such number lets nothing through.
pub(super) fn cap(stored: i64) -> u32 {
    u32::try_from(stored).unwrap_or(0)
}

/// A key and its project as a backend found them. Each stored list of a key,
/// and the project's limits, may fail to be read on its own.
pub(super) struct FoundRow {
    pub key: KeyRow,
    pub project_id: i64,
    pub project_providers: Option<String>,
    pub project_enabled: bool,
    pub project_limits: Result<Option<String>, StoreError>,
    pub project_uncounted_since: Option<i64>,
    pub project_parallel: Option<i64>,
}

impl Store {
    /// Creates a key and returns it with its plaintext, which cannot be
    /// recovered later.
    pub async fn create_key(
        &self,
        label: &str,
        providers: Option<&[String]>,
    ) -> Result<(GatewayKey, String), StoreError> {
        self.create_key_with_limits(label, providers, &[]).await
    }

    /// `create_key` for a key that carries limit rules from its first moment,
    /// so it is never stored without them.
    pub async fn create_key_with_limits(
        &self,
        label: &str,
        providers: Option<&[String]>,
        rules: &[LimitRule],
    ) -> Result<(GatewayKey, String), StoreError> {
        self.create_key_in(DEFAULT_PROJECT, label, providers, rules)
            .await
    }

    /// Creates a key in a project. Its provider list, when it has one, may name
    /// only providers the project allows.
    pub async fn create_key_in(
        &self,
        project: &str,
        label: &str,
        providers: Option<&[String]>,
        rules: &[LimitRule],
    ) -> Result<(GatewayKey, String), StoreError> {
        self.create_key_at(project, label, providers, rules, KeyTimes::default())
            .await
    }

    /// `create_key_in` for a key whose times are known.
    pub async fn create_key_at(
        &self,
        project: &str,
        label: &str,
        providers: Option<&[String]>,
        rules: &[LimitRule],
        times: KeyTimes,
    ) -> Result<(GatewayKey, String), StoreError> {
        self.create_key_if(project, None, label, providers, rules, times)
            .await
    }

    pub(crate) async fn create_key_if(
        &self,
        project: &str,
        expected: Option<i64>,
        label: &str,
        providers: Option<&[String]>,
        rules: &[LimitRule],
        times: KeyTimes,
    ) -> Result<(GatewayKey, String), StoreError> {
        let limits = stored_limits(rules)?;
        let plain = new_plaintext();
        let row = NewRow {
            expected,
            project: project.to_string(),
            label: label.to_string(),
            hash: hash(&plain),
            providers: providers.map(<[String]>::to_vec),
            limits,
            created_at: times.created.map(millis),
            expires_at: times.expires.map(millis),
        };
        let id = match &*self.backend {
            Backend::Sqlite(db) => db.insert_key(row).await?,
            Backend::Postgres(db) => db.insert_key(row).await?,
        };
        let key = GatewayKey {
            id,
            label: label.to_string(),
            project: project.to_string(),
            providers: providers.map(<[String]>::to_vec),
            enabled: true,
        };
        Ok((key, plain))
    }

    /// Changes what is given, all of it or nothing. A key whose project or
    /// providers are given must end up naming only providers that its project
    /// allows.
    pub async fn edit_key(&self, id: i64, change: KeyChange) -> Result<(), StoreError> {
        self.write_key(id, change, None).await
    }

    pub(crate) async fn save_key(
        &self,
        old: KeySnapshot,
        change: KeyChange,
        destination: i64,
        rules: Option<&[LimitRule]>,
    ) -> Result<(), StoreError> {
        let limits = rules.map(stored_limits).transpose()?;
        self.write_key(
            old.id,
            change,
            Some(KeyForm {
                old,
                destination,
                limits,
            }),
        )
        .await
    }

    async fn write_key(
        &self,
        id: i64,
        change: KeyChange,
        form: Option<KeyForm>,
    ) -> Result<(), StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.edit_key(id, change, form).await,
            Backend::Postgres(db) => db.edit_key(id, change, form).await,
        }
    }

    /// Gives the key a new secret and returns its plaintext, which cannot be
    /// recovered later. The old one is no key from then on.
    pub async fn replace_key(&self, id: i64) -> Result<String, StoreError> {
        let plain = new_plaintext();
        let found = match &*self.backend {
            Backend::Sqlite(db) => db.set_key_hash(id, hash(&plain)).await?,
            Backend::Postgres(db) => db.set_key_hash(id, hash(&plain)).await?,
        };
        found.then_some(plain).ok_or(StoreError::NoSuchKey)
    }

    /// Deletes a key for good. Its row stays, for the usage recorded of it,
    /// under a label that frees the old one and with a hash of no plaintext.
    pub async fn delete_key(&self, id: i64) -> Result<(), StoreError> {
        let nobodys: [u8; 32] = rand::random();
        let found = match &*self.backend {
            Backend::Sqlite(db) => db.delete_key(id, nobodys).await?,
            Backend::Postgres(db) => db.delete_key(id, nobodys).await?,
        };
        found.then_some(()).ok_or(StoreError::NoSuchKey)
    }

    /// The key matching `presented`, whether or not it or its project is
    /// enabled, with its project and the limits of both, read together. A
    /// deleted key is not found.
    pub async fn find_key(&self, presented: &str) -> Result<Option<FoundKey>, StoreError> {
        let row = match &*self.backend {
            Backend::Sqlite(db) => db.key_by_hash(hash(presented)).await?,
            Backend::Postgres(db) => db.key_by_hash(hash(presented)).await?,
        };
        row.map(found_key).transpose()
    }

    pub async fn list_keys(&self) -> Result<Vec<GatewayKey>, StoreError> {
        let rows = match &*self.backend {
            Backend::Sqlite(db) => db.keys().await?,
            Backend::Postgres(db) => db.keys().await?,
        };
        rows.into_iter().map(gateway_key).collect()
    }

    /// Returns false when there is no key with that id.
    pub async fn set_key_enabled(&self, id: i64, enabled: bool) -> Result<bool, StoreError> {
        match &*self.backend {
            Backend::Sqlite(db) => db.set_key_enabled(id, enabled).await,
            Backend::Postgres(db) => db.set_key_enabled(id, enabled).await,
        }
    }

    /// Replaces the key's limit rules. Returns false when there is no key with
    /// that id.
    pub async fn set_key_limits(&self, id: i64, rules: &[LimitRule]) -> Result<bool, StoreError> {
        let list = stored_limits(rules)?;
        match &*self.backend {
            Backend::Sqlite(db) => db.set_key_limits(id, list).await,
            Backend::Postgres(db) => db.set_key_limits(id, list).await,
        }
    }

    /// The key's limit rules; none for a key that does not exist. A stored list
    /// that cannot be read is an error, never an absence of limits.
    pub async fn key_limits(&self, id: i64) -> Result<Vec<LimitRule>, StoreError> {
        let stored = match &*self.backend {
            Backend::Sqlite(db) => db.key_limits(id).await?,
            Backend::Postgres(db) => db.key_limits(id).await?,
        };
        read_limits(stored)
    }

    /// The project each of these keys is in now. A key that is not there is
    /// left out, so its rows count for no project, as the stored ones do.
    pub(super) async fn key_projects(&self, ids: &[i64]) -> Result<HashMap<i64, i64>, StoreError> {
        let ids = ids.to_vec();
        let rows = match &*self.backend {
            Backend::Sqlite(db) => db.key_projects(ids).await?,
            Backend::Postgres(db) => db.key_projects(ids).await?,
        };
        Ok(rows.into_iter().collect())
    }
}

/// The rules of a stored list; none when nothing is stored.
pub(super) fn read_limits(stored: Option<String>) -> Result<Vec<LimitRule>, StoreError> {
    let Some(json) = stored else {
        return Ok(Vec::new());
    };
    serde_json::from_str::<Vec<LimitRule>>(&json)
        .ok()
        .filter(|rules| limits::valid(rules))
        .ok_or(StoreError::LimitList)
}

/// The rules as they are stored: JSON, or nothing when there are none.
pub(super) fn stored_limits(rules: &[LimitRule]) -> Result<Option<String>, StoreError> {
    if !limits::valid(rules) {
        return Err(StoreError::InvalidLimits);
    }
    (!rules.is_empty())
        .then(|| serde_json::to_string(rules))
        .transpose()
        .map_err(|_| StoreError::InvalidLimits)
}

/// The providers of a stored list; `None`, which allows all, when nothing is
/// stored. A list that cannot be read is an error, never that.
pub(super) fn read_providers(stored: Option<String>) -> Result<Option<Vec<String>>, StoreError> {
    let read = stored.map(|json| serde_json::from_str(&json));
    Ok(read.transpose()?)
}

/// The providers as they are stored: JSON, or nothing when all are allowed.
pub(super) fn stored_providers(providers: Option<&[String]>) -> Result<Option<String>, StoreError> {
    Ok(providers.map(serde_json::to_string).transpose()?)
}

/// Refuses a key's list that names a provider its project does not allow. The
/// first such name in the key's order is the one given. A key without a list of
/// its own may be in any project.
pub(super) fn check_within(
    key: Option<&[String]>,
    project: Option<String>,
) -> Result<(), StoreError> {
    let Some(key) = key else {
        return Ok(());
    };
    let Some(allowed) = read_providers(project)? else {
        return Ok(());
    };
    match key.iter().find(|name| !allowed.contains(name)) {
        Some(name) => Err(StoreError::ProviderNotInProject(name.clone())),
        None => Ok(()),
    }
}

/// Holds what an edit would leave, a new or kept list in a new or kept
/// project, to `check_within`, unless it changes neither: a key can be renamed
/// after its project was narrowed. Returns the list to store, or `None` to keep
/// the stored one, which then has to be readable.
pub(super) fn checked_list(
    change: &KeyChange,
    stored: Result<Option<String>, StoreError>,
    project: Option<String>,
) -> Result<Option<Option<String>>, StoreError> {
    let providers = change.providers.as_ref();
    let resulting = match providers {
        None => read_providers(stored?)?,
        Some(Providers::All) => None,
        Some(Providers::Only(only)) => Some(only.clone()),
    };
    if providers.is_some() || change.project.is_some() {
        check_within(resulting.as_deref(), project)?;
    }
    providers
        .map(|_| stored_providers(resulting.as_deref()))
        .transpose()
}

fn new_plaintext() -> String {
    let random: [u8; KEY_RANDOM_BYTES] = rand::random();
    format!("{KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(random))
}

fn hash(plain: &str) -> [u8; 32] {
    Sha256::digest(plain.as_bytes()).into()
}

fn gateway_key(row: KeyRow) -> Result<GatewayKey, StoreError> {
    Ok(GatewayKey {
        id: row.id,
        label: row.label,
        project: row.project,
        providers: read_providers(row.providers?)?,
        enabled: row.enabled,
    })
}

fn found_key(mut row: FoundRow) -> Result<FoundKey, StoreError> {
    let limits = std::mem::replace(&mut row.key.limits, Ok(None));
    let uncounted = row.key.uncounted_since;
    let (expires_at, parallel) = (row.key.expires_at, row.key.parallel);
    Ok(FoundKey {
        key: gateway_key(row.key)?,
        limits: limits.and_then(read_limits),
        uncounted_since: uncounted.map(time),
        expires_at: expires_at.map(time),
        parallel: parallel.map(cap),
        project: FoundProject {
            id: row.project_id,
            providers: read_providers(row.project_providers)?,
            enabled: row.project_enabled,
            limits: row.project_limits.and_then(read_limits),
            uncounted_since: row.project_uncounted_since.map(time),
            parallel: row.project_parallel.map(cap),
        },
    })
}

#[cfg(test)]
mod tests;
