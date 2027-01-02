//! The rules that say what needs the operator, for the first page of the web
//! UI and for the alerts. The alerts look at failed requests as well.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use crate::admin::{AccountInfo, KeyInfo, ProjectInfo};
use crate::calendar::brief;
use crate::config::ProviderConfig;
use crate::refusals::Refused;

/// How long before its expiry a key needs attention.
pub(crate) const SOON: Duration = Duration::from_secs(7 * 86_400);
/// How far back unknown keys are looked at: this hour and the one before.
pub(crate) const LATELY: Duration = Duration::from_secs(3600);
/// How many requests with an unknown key are more than a mistake.
const MANY: u64 = 20;

/// The accounts of one provider that is configured, at least one.
pub(crate) struct OfProvider<'a> {
    pub provider: &'a str,
    pub accounts: Vec<&'a AccountInfo>,
}

impl OfProvider<'_> {
    pub fn has_ready(&self) -> bool {
        self.accounts.iter().any(|one| one.state == "active")
    }

    /// Resting and full ones are still tried when there is no other.
    pub fn has_resting(&self) -> bool {
        let mut states = self.accounts.iter().map(|one| one.state.as_str());
        states.any(|state| matches!(state, "cooling" | "full"))
    }
}

/// By provider. Requests go only to one that is configured.
pub(crate) fn by_provider<'a>(
    accounts: &'a [AccountInfo],
    configured: &BTreeMap<String, ProviderConfig>,
) -> Vec<OfProvider<'a>> {
    let mut by: BTreeMap<&str, Vec<&AccountInfo>> = BTreeMap::new();
    for account in accounts {
        by.entry(&account.provider).or_default().push(account);
    }
    by.into_iter()
        .filter(|(provider, _)| configured.contains_key(*provider))
        .map(|(provider, accounts)| OfProvider { provider, accounts })
        .collect()
}

/// Whether the account is out of use, and not because the operator disabled it.
pub(crate) fn stopped_by_itself(account: &AccountInfo) -> bool {
    let reason = account.reason.as_deref().unwrap_or("disabled");
    match account.state.as_str() {
        "active" => false,
        "disabled" => !reason.starts_with("disabled"),
        _ => true,
    }
}

/// The state of an account in words. `now` is in RFC 3339.
pub(crate) fn words(account: &AccountInfo, now: &str) -> String {
    let reason = account.reason.as_deref().unwrap_or_default();
    match account.state.as_str() {
        "active" => "Ready".to_string(),
        "cooling" => {
            let why = match reason {
                "quota" => "out of quota",
                "transient" => "after an error",
                "rejected" => "the request was rejected",
                "key_refused" => "the provider refused its key",
                other => other,
            };
            let until = account.until.as_deref().unwrap_or_default();
            format!("Resting until {}, {why}", brief(until, now))
        }
        // The reason names the limit that is spent.
        "full" => match account.until.as_deref() {
            Some(until) => format!("Full until {}, {reason}", brief(until, now)),
            None => format!("Full, {reason}"),
        },
        "unreadable" => format!("Secret unreadable: {reason}"),
        "stuck" => format!("Stuck: {reason}"),
        // Most reasons say so themselves.
        _ => match reason.strip_prefix("disabled ") {
            Some(how) => format!("Disabled {how}"),
            None if reason.is_empty() => "Disabled".to_string(),
            None => format!("Disabled: {reason}"),
        },
    }
}

/// The keys that the operator means to work: one of a disabled project is as
/// stopped as it was wanted.
pub(crate) fn wanted<'a>(
    keys: &'a [KeyInfo],
    projects: &'a [ProjectInfo],
) -> impl Iterator<Item = &'a KeyInfo> {
    keys.iter().filter(|key| {
        let project = projects.iter().find(|project| project.name == key.project);
        key.enabled && project.is_some_and(|project| project.enabled)
    })
}

/// When a key ended, or soon will.
pub(crate) enum Expiry {
    Ended(SystemTime),
    Soon(SystemTime),
}

pub(crate) fn expiry(key: &KeyInfo, now: SystemTime) -> Option<Expiry> {
    match key.expires {
        Some(at) if at <= now => Some(Expiry::Ended(at)),
        Some(at) if at <= now + SOON => Some(Expiry::Soon(at)),
        _ => None,
    }
}

/// How many requests with a key that is none came lately, and since when, if
/// they are many: somebody who guesses keys, or a tool that was not given its
/// new one.
pub(crate) fn unknown_keys(rows: &[Refused], now: SystemTime) -> Option<(u64, SystemTime)> {
    let from = now.checked_sub(LATELY).unwrap_or(now);
    let lately = rows
        .iter()
        .filter(|row| row.key_id.is_none() && row.hour + LATELY > from);
    let (count, since) = lately.fold((0, now), |(count, since), row| {
        (count + row.count, since.min(row.hour))
    });
    (count >= MANY).then_some((count, since))
}
