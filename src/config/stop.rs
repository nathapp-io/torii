//! How long a stop waits for the requests in flight.

use std::time::Duration;

use serde::Deserialize;

use super::ConfigError;

/// A stop goes on serving for this long by default after its signal.
const DEFAULT_WAIT_SECS: u64 = 0;
/// An hour is as long as a stop may go on serving.
const MAX_WAIT_SECS: u64 = 3600;
/// The time a stop gives the replies in flight, as before there was a setting.
const DEFAULT_FINISH_SECS: u64 = 3;
const MIN_FINISH_SECS: u64 = 1;
const MAX_FINISH_SECS: u64 = 86400;

/// What a stop of a serving gateway does: it goes on serving for `wait` after
/// its signal, and then gives the replies in flight `finish` to end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopConfig {
    pub wait: Duration,
    pub finish: Duration,
}

/// The `[stop]` table as the file spells it.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawStop {
    wait_secs: Option<u64>,
    finish_secs: Option<u64>,
}

/// The table's settings, within their limits. An error names the setting first
/// and what it allows second, and never repeats a value.
pub(crate) fn read(raw: Option<RawStop>) -> Result<StopConfig, ConfigError> {
    let raw = raw.unwrap_or_default();
    let wait_secs = raw.wait_secs.unwrap_or(DEFAULT_WAIT_SECS);
    if wait_secs > MAX_WAIT_SECS {
        return Err(ConfigError::Range("stop.wait_secs", "0 to 3600"));
    }
    let finish_secs = raw.finish_secs.unwrap_or(DEFAULT_FINISH_SECS);
    if !(MIN_FINISH_SECS..=MAX_FINISH_SECS).contains(&finish_secs) {
        return Err(ConfigError::Range("stop.finish_secs", "1 to 86400"));
    }
    Ok(StopConfig {
        wait: Duration::from_secs(wait_secs),
        finish: Duration::from_secs(finish_secs),
    })
}
