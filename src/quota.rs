//! How full a provider says an account's own limits are, such as those of a
//! subscription. It is shown and told, and the order in which the accounts are
//! tried goes by it; no request is refused or held up for it.

mod ask;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

pub use ask::Asking;
pub(crate) use ask::keep_asking;

use crate::calendar::{parse_rfc3339, rfc3339, short};

const HOUR: u64 = 60;
const DAY: u64 = 24 * HOUR;
/// The names of opencode's limits, and how long each is, in minutes.
const OPENCODE: [(&str, u64); 3] = [
    ("rolling", 5 * HOUR),
    ("weekly", 7 * DAY),
    ("monthly", MONTH),
];
/// Of 30 days; no other length is called a month.
const MONTH: u64 = 30 * DAY;

/// One limit of an account, as the provider last told.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    /// By its length: `5h`, `week`, `month` or such as `3d`; `total` for one that
    /// never resets.
    pub name: String,
    /// How much is used, from 0 to 100.
    pub percent: f64,
    /// `None` when it never does.
    pub resets: Option<SystemTime>,
    pub seen: SystemTime,
}

/// A limit as it is listed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaInfo {
    pub limit: String,
    /// Rounded down, so that only a spent one reads as full.
    pub percent: u8,
    /// These in RFC 3339. Left out when it never resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<String>,
    pub seen: String,
}

impl From<Limit> for QuotaInfo {
    fn from(limit: Limit) -> QuotaInfo {
        QuotaInfo {
            limit: limit.name,
            percent: limit.percent.floor() as u8,
            resets: limit.resets.map(rfc3339),
            seen: rfc3339(limit.seen),
        }
    }
}

/// Such as `5h 30% (15:00), week 82% (4 Jan)`; `-` when nothing is known.
/// `now` is in RFC 3339.
pub(crate) fn words(quota: &[QuotaInfo], now: &str) -> String {
    if quota.is_empty() {
        return "-".to_string();
    }
    let each = quota.iter().map(|one| {
        let used = format!("{} {}%", one.limit, one.percent);
        match &one.resets {
            Some(resets) => format!("{used} ({})", short(resets, now)),
            None => used,
        }
    });
    each.collect::<Vec<_>>().join(", ")
}

/// Reads what `quota_path` answers, as opencode or as OpenRouter writes it;
/// `None` when it is neither. Empty when the account has no limits.
pub(crate) fn answer(body: &[u8], now: SystemTime) -> Option<Vec<Limit>> {
    let opencode = opencode(body, now).filter(|limits| !limits.is_empty());
    opencode.or_else(|| openrouter(body, now))
}

/// Reads the budgets that OpenRouter lists for a key, its own limit among them,
/// shortest first. Of several that reset together, the fullest counts, as it is
/// the first to refuse. `None` when it is not that, or when one makes no sense:
/// it may be the fullest.
fn openrouter(body: &[u8], now: SystemTime) -> Option<Vec<Limit>> {
    #[derive(Deserialize)]
    struct Reply {
        data: Data,
    }
    #[derive(Deserialize)]
    struct Data {
        budgets: Vec<Budget>,
    }
    #[derive(Deserialize)]
    struct Budget {
        limit_usd: f64,
        spend_usd: f64,
        reset_interval: Option<String>,
        resets_at: Option<String>,
    }
    const NAMES: [&str; 4] = ["day", "week", "month", "total"];
    let Reply { data } = serde_json::from_slice(body).ok()?;
    let mut fullest: [Option<Limit>; 4] = [const { None }; 4];
    for budget in data.budgets {
        let at = match budget.reset_interval.as_deref() {
            Some("daily") => 0,
            Some("weekly") => 1,
            Some("monthly") => 2,
            None => 3,
            Some(_) => return None,
        };
        let resets = match at {
            3 => None,
            _ => Some(parse_rfc3339(budget.resets_at.as_deref()?)?),
        };
        // One of nothing is spent from the start.
        let percent = match budget.limit_usd {
            0.0 => 100.0,
            limit if limit > 0.0 => (budget.spend_usd / limit * 100.0).max(0.0),
            _ => return None,
        };
        let limit = checked(NAMES[at].to_string(), percent, resets, now)?;
        let known = &mut fullest[at];
        if known.as_ref().is_none_or(|one| one.percent < limit.percent) {
            *known = Some(limit);
        }
    }
    Some(fullest.into_iter().flatten().collect())
}

/// Reads what opencode answers for its usage; `None` when it is not that. A
/// limit that makes no sense is left out.
fn opencode(body: &[u8], now: SystemTime) -> Option<Vec<Limit>> {
    #[derive(Deserialize)]
    struct Reply {
        usage: serde_json::Map<String, serde_json::Value>,
    }
    let Reply { usage } = serde_json::from_slice(body).ok()?;
    let limits = OPENCODE.iter().filter_map(|(name, minutes)| {
        let one = usage.get(*name)?;
        let resets = parse_rfc3339(one.get("resetsAt")?.as_str()?)?;
        limit(one.get("percent")?.as_f64()?, *minutes, resets, now)
    });
    Some(limits.collect())
}

/// Reads the headers that ChatGPT sends with a reply to Codex, shortest limit
/// first. Which of the two is called primary differs between plans.
pub(crate) fn codex(headers: &HeaderMap, now: SystemTime) -> Vec<Limit> {
    let text = |which: &str, what: &str| {
        let value = headers.get(format!("x-codex-{which}-{what}"))?;
        value.to_str().ok().map(str::trim)
    };
    let read = |which: &str| {
        let percent = text(which, "used-percent")?.parse().ok()?;
        let minutes = text(which, "window-minutes")?.parse().ok()?;
        let resets = text(which, "reset-at")?.parse().ok()?;
        let resets = UNIX_EPOCH.checked_add(Duration::from_secs(resets))?;
        Some((minutes, limit(percent, minutes, resets, now)?))
    };
    let mut limits: Vec<(u64, Limit)> = ["primary", "secondary"]
        .iter()
        .filter_map(|which| read(which))
        .collect();
    limits.sort_by_key(|(minutes, _)| *minutes);
    // Two of one length could not be told apart.
    limits.dedup_by_key(|(minutes, _)| *minutes);
    limits.into_iter().map(|(_, limit)| limit).collect()
}

fn limit(percent: f64, minutes: u64, resets: SystemTime, now: SystemTime) -> Option<Limit> {
    checked(name(minutes)?, percent, Some(resets), now)
}

fn checked(
    name: String,
    percent: f64,
    resets: Option<SystemTime>,
    now: SystemTime,
) -> Option<Limit> {
    // A time that cannot be written as a date is none.
    let latest = now.checked_add(Duration::from_secs(400 * DAY * 60))?;
    let is_time = resets.is_none_or(|resets| resets > now && resets <= latest);
    if !(percent >= 0.0 && percent.is_finite()) || !is_time {
        return None;
    }
    Some(Limit {
        name,
        percent: percent.min(100.0),
        resets,
        seen: now,
    })
}

fn name(minutes: u64) -> Option<String> {
    Some(match minutes {
        0 => return None,
        MONTH => "month".to_string(),
        _ if minutes == 7 * DAY => "week".to_string(),
        _ if minutes.is_multiple_of(DAY) => format!("{}d", minutes / DAY),
        _ if minutes.is_multiple_of(HOUR) => format!("{}h", minutes / HOUR),
        _ => format!("{minutes}min"),
    })
}

#[cfg(test)]
mod tests;
