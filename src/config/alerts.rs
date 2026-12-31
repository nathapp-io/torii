//! The `[alerts]` table: what is run when something needs the operator.

use serde::Deserialize;

use super::ConfigError;

const DEFAULT_LIMIT_PERCENT: u8 = 80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertsConfig {
    /// The program, by an absolute path, and its arguments; no alerts when
    /// `None`.
    pub command: Option<Vec<String>>,
    /// How full a limit is when it is first told of.
    pub limit_percent: u8,
}

/// The table as the file spells it.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawAlerts {
    command: Option<Vec<String>>,
    limit_percent: Option<u8>,
}

/// An error never repeats a value.
pub(crate) fn read(raw: Option<RawAlerts>) -> Result<AlertsConfig, ConfigError> {
    let raw = raw.unwrap_or_default();
    if raw.command.as_deref().is_some_and(|words| !runs(words)) {
        return Err(ConfigError::Range(
            "alerts.command",
            "a list: the absolute path of a program, then its arguments",
        ));
    }
    let limit_percent = raw.limit_percent.unwrap_or(DEFAULT_LIMIT_PERCENT);
    if !(1..=99).contains(&limit_percent) {
        return Err(ConfigError::Range("alerts.limit_percent", "1 to 99"));
    }
    Ok(AlertsConfig {
        command: raw.command,
        limit_percent,
    })
}

/// No shell looks for the program, so its path has to be whole.
fn runs(words: &[String]) -> bool {
    let absolute = words.first().is_some_and(|path| path.starts_with('/'));
    absolute && words.iter().all(|word| !word.contains('\0'))
}

#[cfg(test)]
mod tests;
