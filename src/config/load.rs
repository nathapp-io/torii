//! The `[load]` table: how much of the gateway one key may take at a time.

use serde::Deserialize;

use super::ConfigError;
use crate::usage::MAX_BODY_BYTES;

/// The most requests under way that a cap may allow.
pub const MAX_PARALLEL: u32 = 4096;
const DEFAULT_BODY_MEMORY_MB: u64 = 512;
/// One body of the largest size that is kept.
const MIN_BODY_MEMORY_MB: u64 = 32;
const MAX_BODY_MEMORY_MB: u64 = 65536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadConfig {
    /// Requests that one key may have under way; `None` is no cap.
    pub parallel_per_key: Option<u32>,
    /// The same for all keys of a project together.
    pub parallel_per_project: Option<u32>,
    /// Bytes of request bodies kept for another attempt, over all requests.
    pub body_memory: u64,
}

impl LoadConfig {
    /// Bytes of replies kept to read their usage, over all requests. Apart from
    /// the bodies, so that large ones do not leave the use of others unread.
    pub fn reply_memory(&self) -> u64 {
        self.body_memory / 2
    }

    /// Bytes of them that the replies to one key may take: a quarter, and
    /// always enough for one of the largest that is read.
    pub fn reply_share(&self) -> u64 {
        (self.reply_memory() / 4).max(MAX_BODY_BYTES as u64)
    }
}

/// The table as the file spells it.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawLoad {
    parallel_per_key: Option<u32>,
    parallel_per_project: Option<u32>,
    body_memory_mb: Option<u64>,
}

/// The table's settings, within their limits. An error never repeats a value.
pub(crate) fn read(raw: Option<RawLoad>) -> Result<LoadConfig, ConfigError> {
    let raw = raw.unwrap_or_default();
    let parallel = |name, value: Option<u32>| match value {
        Some(value) if !(1..=MAX_PARALLEL).contains(&value) => {
            Err(ConfigError::Range(name, "1 to 4096"))
        }
        value => Ok(value),
    };
    let body_memory_mb = raw.body_memory_mb.unwrap_or(DEFAULT_BODY_MEMORY_MB);
    if !(MIN_BODY_MEMORY_MB..=MAX_BODY_MEMORY_MB).contains(&body_memory_mb) {
        return Err(ConfigError::Range("load.body_memory_mb", "32 to 65536"));
    }
    Ok(LoadConfig {
        parallel_per_key: parallel("load.parallel_per_key", raw.parallel_per_key)?,
        parallel_per_project: parallel("load.parallel_per_project", raw.parallel_per_project)?,
        body_memory: body_memory_mb << 20,
    })
}

#[cfg(test)]
mod tests;
