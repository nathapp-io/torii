//! Until when a key works and when it was last used, in words.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use maud::{Html as Markup, html};

use super::figures::{stamp, time};
use super::layout::{Listed, View};
use crate::admin::{self, KeyInfo};
use crate::limits::{Metric, Window};
use crate::store::Scope;
use crate::ui::numbers::WAIT;

const DAY: Duration = Duration::from_secs(86_400);
/// How long before its expiry a key needs attention.
const SOON: Duration = Duration::from_secs(7 * 86_400);
/// How long a key lies idle before it does.
const IDLE_DAYS: u64 = 30;

/// When each key was last used; nothing when that could not be read in time.
pub(super) struct LastUse(Option<HashMap<i64, SystemTime>>);

impl LastUse {
    pub async fn read(listed: &Listed) -> LastUse {
        let read = tokio::time::timeout(WAIT, admin::last_used(&listed.state)).await;
        LastUse(read.ok().and_then(Result::ok))
    }
}

pub(super) fn expired(key: &KeyInfo, now: SystemTime) -> bool {
    key.expires.is_some_and(|at| at <= now)
}

/// The state of a key that nothing else stops.
pub(super) fn enabled(key: &KeyInfo, now: SystemTime) -> Markup {
    let until = key.expires.map(stamp);
    html! {
        @if let Some(until) = until {
            span data-utc=(until) { "Enabled until " (time(&until, &stamp(now))) }
        } @else {
            "Enabled"
        }
    }
}

/// The state of a key that has expired.
pub(super) fn ended(key: &KeyInfo, now: SystemTime) -> Markup {
    let at = key.expires.map(stamp).unwrap_or_default();
    html! {
        span class="reached" data-utc=(at) { "Expired " (time(&at, &stamp(now))) ", refused" }
    }
}

/// Said under the requests of today, when there were none.
pub(super) fn last_use(view: &View, last: &LastUse, key: &KeyInfo) -> Markup {
    let now = view.listed.state.clock.now();
    let used_today = view
        .numbers
        .used(Scope::Key(key.id), Window::Day, Metric::Requests);
    let words = match (&last.0, used_today) {
        (Some(last), Some(0.0)) => match last.get(&key.id) {
            None => Some("never used".to_string()),
            Some(&at) => match day(now).saturating_sub(day(at)) {
                // Since the numbers of today were read.
                0 => None,
                1 => Some("last used yesterday".to_string()),
                days => Some(format!("last used {days} days ago")),
            },
        },
        _ => None,
    };
    html! {
        @if let Some(words) = words { " " span class="last-use muted" { (words) } }
    }
}

fn day(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / DAY.as_secs()
}

/// What the first page says of a key that has expired, soon will, or lies
/// idle, and the time in it. `None` when there is nothing to say.
pub(super) fn attention(
    key: &KeyInfo,
    last: &LastUse,
    now: SystemTime,
) -> Option<(String, Option<String>)> {
    let shown = |at: SystemTime| (time(&stamp(at), &stamp(now)), Some(stamp(at)));
    match key.expires {
        Some(at) if at <= now => {
            let (ended, at) = shown(at);
            return Some((format!("Expired {ended}, so its requests are refused"), at));
        }
        Some(at) if at <= now + SOON => {
            let (ends, at) = shown(at);
            return Some((format!("Expires {ends}"), at));
        }
        _ => {}
    }
    let days = |since: SystemTime| {
        let days = now.duration_since(since).unwrap_or_default().as_secs() / DAY.as_secs();
        Some(days).filter(|days| *days >= IDLE_DAYS)
    };
    let says = match last.0.as_ref()?.get(&key.id) {
        Some(&at) => format!("Not used for {} days", days(at)?),
        None => format!("Never used, made {} days ago", days(key.created?)?),
    };
    Some((says, None))
}
