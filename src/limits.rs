//! Request, token and cost ceilings of a gateway key, and of a project whose
//! keys share them, per UTC calendar window.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::store::{Scope, Store, StoreError, Totals};

const DAY_SECS: u64 = 86_400;
/// From any first of a month, this many days on is inside the next month.
const INTO_NEXT_MONTH_DAYS: u64 = 32;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Window {
    Day,
    Week,
    Month,
}

/// In the order that breaks a tie between rules.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Metric {
    Requests,
    Tokens,
    #[serde(rename = "cost")]
    CostUsd,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct LimitRule {
    pub window: Window,
    pub metric: Metric,
    pub ceiling: f64,
}

#[derive(Clone, PartialEq, Debug, thiserror::Error)]
pub enum LimitParseError {
    #[error("a limit is written <window>:<metric>=<ceiling>")]
    Form,
    #[error("the window must be day, week or month")]
    Window,
    #[error("the metric must be requests, tokens or cost")]
    Metric,
    #[error("the ceiling must be a number greater than 0")]
    Ceiling,
}

impl Window {
    fn name(self) -> &'static str {
        match self {
            Window::Day => "day",
            Window::Week => "week",
            Window::Month => "month",
        }
    }
}

impl Metric {
    fn name(self) -> &'static str {
        match self {
            Metric::Requests => "requests",
            Metric::Tokens => "tokens",
            Metric::CostUsd => "cost",
        }
    }
}

impl LimitRule {
    /// The rule as `key limit` accepts it, and `parse_rule` reads it.
    pub fn as_argument(&self) -> String {
        let (window, metric) = (self.window.name(), self.metric.name());
        format!("{window}:{metric}={}", self.ceiling)
    }

    fn reached(&self, totals: &Totals) -> bool {
        let used = match self.metric {
            Metric::Requests => totals.requests as f64,
            Metric::Tokens => totals.tokens as f64,
            Metric::CostUsd => totals.cost_usd,
        };
        used >= self.ceiling
    }
}

/// `<window> <metric> <ceiling>`. A whole ceiling prints without a point.
impl fmt::Display for LimitRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (window, metric) = (self.window.name(), self.metric.name());
        write!(f, "{window} {metric} {}", self.ceiling)
    }
}

/// Whether the rules can be kept on a key: every ceiling finite and above 0,
/// and at most one rule for each window and metric.
pub(crate) fn valid(rules: &[LimitRule]) -> bool {
    rules.iter().enumerate().all(|(index, rule)| {
        let repeated = rules[..index]
            .iter()
            .any(|other| other.window == rule.window && other.metric == rule.metric);
        rule.ceiling.is_finite() && rule.ceiling > 0.0 && !repeated
    })
}

/// Reads a rule such as `day:requests=500`.
pub fn parse_rule(text: &str) -> Result<LimitRule, LimitParseError> {
    let (window, rest) = text.split_once(':').ok_or(LimitParseError::Form)?;
    let (metric, ceiling) = rest.split_once('=').ok_or(LimitParseError::Form)?;
    let window = [Window::Day, Window::Week, Window::Month]
        .into_iter()
        .find(|known| known.name() == window)
        .ok_or(LimitParseError::Window)?;
    let metric = [Metric::Requests, Metric::Tokens, Metric::CostUsd]
        .into_iter()
        .find(|known| known.name() == metric)
        .ok_or(LimitParseError::Metric)?;
    let ceiling = ceiling.parse().map_err(|_| LimitParseError::Ceiling)?;
    let rule = LimitRule {
        window,
        metric,
        ceiling,
    };
    if !valid(std::slice::from_ref(&rule)) {
        return Err(LimitParseError::Ceiling);
    }
    Ok(rule)
}

/// Whole days since 1970; an earlier time counts as 1970.
fn days_since_epoch(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / DAY_SECS
}

/// The day of the month, from 1, of a day counted from 1970. This is Howard
/// Hinnant's `civil_from_days`, which counts years from 1 March.
fn day_of_month(days: u64) -> u64 {
    // Days since 0000-03-01, taken within its 400-year cycle.
    let day_of_era = (days + 719_468) % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    day_of_year - (153 * month_from_march + 2) / 5 + 1
}

fn first_day(window: Window, days: u64) -> u64 {
    match window {
        Window::Day => days,
        // 1970-01-01 was a Thursday, three days after a Monday.
        Window::Week => days.saturating_sub((days + 3) % 7),
        Window::Month => days.saturating_sub(day_of_month(days) - 1),
    }
}

fn midnight(days: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(days * DAY_SECS)
}

/// The start of the window holding `now`, in UTC: midnight today, Monday 00:00,
/// or the first of the month.
pub fn window_start(window: Window, now: SystemTime) -> SystemTime {
    midnight(first_day(window, days_since_epoch(now)))
}

/// The start of the window after the one holding `now`.
pub fn window_end(window: Window, now: SystemTime) -> SystemTime {
    let today = days_since_epoch(now);
    let end = match window {
        Window::Day => today + 1,
        // Not from `first_day`, which cannot go back before 1970.
        Window::Week => today + 7 - (today + 3) % 7,
        Window::Month => first_day(window, first_day(window, today) + INTO_NEXT_MONTH_DAYS),
    };
    midnight(end)
}

/// The rules of one scope.
pub struct Rules<'a> {
    pub scope: Scope,
    pub rules: &'a [LimitRule],
}

/// A rule that is at or over its ceiling, and whose it is.
#[derive(Clone, PartialEq, Debug)]
pub struct Reached {
    pub scope: Scope,
    pub rule: LimitRule,
}

/// The rule that refuses a request at `now`, if any: of those of the key and of
/// its project that are at or over their ceiling, the one whose window ends
/// last, so that a caller who waits for it is not refused again at once. In
/// one window the key's comes before the project's.
pub async fn check(
    store: &Store,
    key: Rules<'_>,
    project: Rules<'_>,
    now: SystemTime,
) -> Result<Option<Reached>, StoreError> {
    let all = || {
        let of_key = key.rules.iter().map(|rule| (key.scope, rule));
        of_key.chain(project.rules.iter().map(|rule| (project.scope, rule)))
    };
    let asked: HashSet<(Scope, Window)> = all().map(|(s, rule)| (s, rule.window)).collect();
    let asked: Vec<(Scope, Window)> = asked.into_iter().collect();
    let of: Vec<(Scope, SystemTime)> = asked
        .iter()
        .map(|&(scope, window)| (scope, window_start(window, now)))
        .collect();
    let totals = store.totals(&of).await?;
    let used: HashMap<(Scope, Window), Totals> = asked.into_iter().zip(totals).collect();
    let reached = all()
        .filter(|&(scope, rule)| {
            let total = used.get(&(scope, rule.window));
            total.is_some_and(|total| rule.reached(total))
        })
        .min_by_key(|&(scope, rule)| {
            let shared = matches!(scope, Scope::Project(_));
            (Reverse(window_end(rule.window, now)), shared, rule.metric)
        });
    Ok(reached.map(|(scope, rule)| Reached {
        scope,
        rule: rule.clone(),
    }))
}

#[cfg(test)]
mod tests;
