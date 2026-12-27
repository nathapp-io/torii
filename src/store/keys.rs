//! Gateway keys. Only the SHA-256 of a key is stored.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use super::{Backend, Store, StoreError};
use crate::limits::{self, LimitRule};

const KEY_PREFIX: &str = "torii_";
const KEY_RANDOM_BYTES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayKey {
    pub id: i64,
    pub label: String,
    /// Providers this key may use; `None` allows all of them.
    pub providers: Option<Vec<String>>,
    pub enabled: bool,
}

pub struct FoundKey {
    pub key: GatewayKey,
    /// An unreadable stored list is an error here, never an absence of limits.
    pub limits: Result<Vec<LimitRule>, StoreError>,
}

/// A key as a backend holds it, its provider list still text.
pub(super) struct KeyRow {
    pub id: i64,
    pub label: String,
    pub providers: Option<String>,
    pub enabled: bool,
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
        let limits = stored_limits(rules)?;
        let random: [u8; KEY_RANDOM_BYTES] = rand::random();
        let plain = format!("{KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(random));
        let list = providers.map(serde_json::to_string).transpose()?;

        let id = match &*self.backend {
            Backend::Sqlite(db) => db.insert_key(label, hash(&plain), list, limits).await?,
            Backend::Postgres(db) => db.insert_key(label, hash(&plain), list, limits).await?,
        };
        let key = GatewayKey {
            id,
            label: label.to_string(),
            providers: providers.map(<[String]>::to_vec),
            enabled: true,
        };
        Ok((key, plain))
    }

    /// The key matching `presented`, whether or not it is enabled, and its
    /// limits, read together.
    pub async fn find_key(&self, presented: &str) -> Result<Option<FoundKey>, StoreError> {
        let row = match &*self.backend {
            Backend::Sqlite(db) => {
                let found = db.key_by_hash(hash(presented)).await?;
                found.map(|(row, limits)| (row, limits.map_err(StoreError::from)))
            }
            Backend::Postgres(db) => db.key_by_hash(hash(presented)).await?,
        };
        row.map(|(row, limits)| {
            Ok(FoundKey {
                key: gateway_key(row)?,
                limits: limits.and_then(read_limits),
            })
        })
        .transpose()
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
}

/// The rules of a stored list; none when nothing is stored.
fn read_limits(stored: Option<String>) -> Result<Vec<LimitRule>, StoreError> {
    let Some(json) = stored else {
        return Ok(Vec::new());
    };
    serde_json::from_str::<Vec<LimitRule>>(&json)
        .ok()
        .filter(|rules| limits::valid(rules))
        .ok_or(StoreError::LimitList)
}

/// The rules as they are stored: JSON, or nothing when there are none.
fn stored_limits(rules: &[LimitRule]) -> Result<Option<String>, StoreError> {
    if !limits::valid(rules) {
        return Err(StoreError::InvalidLimits);
    }
    (!rules.is_empty())
        .then(|| serde_json::to_string(rules))
        .transpose()
        .map_err(|_| StoreError::InvalidLimits)
}

fn hash(plain: &str) -> [u8; 32] {
    Sha256::digest(plain.as_bytes()).into()
}

fn gateway_key(row: KeyRow) -> Result<GatewayKey, StoreError> {
    let providers = row
        .providers
        .map(|json| serde_json::from_str(&json))
        .transpose()?;
    Ok(GatewayKey {
        id: row.id,
        label: row.label,
        providers,
        enabled: row.enabled,
    })
}

#[cfg(test)]
mod tests;
