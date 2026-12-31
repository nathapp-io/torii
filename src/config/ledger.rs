//! The `[ledger]` table: how long the rows of the usage ledger are kept.

use std::time::Duration;

use serde::Deserialize;

use super::ConfigError;

/// More than the longest month, so that a limit always finds all the rows of
/// its window, and a key stopped by one that was not counted stays stopped.
const MIN_KEEP_DAYS: u64 = 35;
const MAX_KEEP_DAYS: u64 = 3650;
const DAY_SECS: u64 = 86_400;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LedgerConfig {
    /// How old a row may get; `None` keeps them all.
    pub keep_days: Option<u64>,
}

impl LedgerConfig {
    pub fn keep(&self) -> Option<Duration> {
        self.keep_days
            .map(|days| Duration::from_secs(days * DAY_SECS))
    }
}

/// The table as the file spells it.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawLedger {
    keep_days: Option<u64>,
}

/// An error never repeats a value.
pub(crate) fn read(raw: Option<RawLedger>) -> Result<LedgerConfig, ConfigError> {
    let keep_days = raw.unwrap_or_default().keep_days;
    if keep_days.is_some_and(|days| !(MIN_KEEP_DAYS..=MAX_KEEP_DAYS).contains(&days)) {
        return Err(ConfigError::Range("ledger.keep_days", "35 to 3650"));
    }
    Ok(LedgerConfig { keep_days })
}

#[cfg(test)]
mod tests;
