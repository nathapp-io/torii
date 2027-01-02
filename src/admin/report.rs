//! What the accounts are doing now, and what has been used.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::{ApiError, StatusRow, UsageRow, accounts, requests};
use crate::AppState;
use crate::limits::{Window, window_start};
use crate::pool::SETTLE_WAIT;
use crate::store::{GroupBy, ReportOf, ReportRow, Step, StepRow, Totals};

pub(super) const DEFAULT_SINCE: &str = "24h";
const SINCE_MAX: u64 = 3660;
const HOUR_SECS: u64 = 3600;
pub(crate) const DAY_SECS: u64 = 86_400;

pub(super) async fn status(
    State(state): State<AppState>,
) -> Result<Json<Vec<StatusRow>>, ApiError> {
    account_status(&state).await.map(Json)
}

/// Each account, its use today and the sessions bound to it. The bindings this
/// instance is still writing are waited for, so that they are counted.
pub(crate) async fn account_status(state: &AppState) -> Result<Vec<StatusRow>, ApiError> {
    state.pool.settled(SETTLE_WAIT).await;
    let used = used_today(state).await?;
    let bound = state.pool.session_counts().await?;
    let accounts = accounts::accounts(state).await?.into_iter();
    let rows = accounts.map(|account| {
        let totals = used.get(&format!("{}/{}", account.provider, account.name));
        StatusRow {
            requests: totals.map_or(0, |t| t.requests),
            tokens: totals.map_or(0, |t| t.tokens),
            sessions: bound.get(&account.id).copied().unwrap_or(0),
            account,
        }
    });
    Ok(rows.collect())
}

/// What each account did since midnight UTC, by `<provider>/<name>`.
pub(crate) async fn used_today(state: &AppState) -> Result<HashMap<String, Totals>, ApiError> {
    let today = window_start(Window::Day, state.clock.now());
    let rows = state.store.report(GroupBy::Account, today).await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.group, row.totals))
        .collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UsageQuery {
    by: Option<String>,
    then: Option<String>,
    since: Option<String>,
    key: Option<i64>,
    /// By name.
    project: Option<String>,
    account: Option<i64>,
    provider: Option<String>,
    model: Option<String>,
    #[serde(default)]
    live_keys: bool,
}

const GROUPINGS: &str = "must be key, project, provider, account, model or tag";

fn grouping(name: &str) -> Option<GroupBy> {
    Some(match name {
        "key" => GroupBy::Key,
        "provider" => GroupBy::Provider,
        "account" => GroupBy::Account,
        "model" => GroupBy::Model,
        "tag" => GroupBy::Tag,
        "project" => GroupBy::Project,
        _ => return None,
    })
}

pub(super) async fn usage(
    State(state): State<AppState>,
    query: Result<Query<UsageQuery>, QueryRejection>,
) -> Result<Json<Vec<UsageRow>>, ApiError> {
    let Ok(Query(query)) = query else {
        return Err(ApiError::invalid(
            "the query may hold `by`, `then`, `since`, `key`, `project`, `account`, `provider`, \
             `model` and `live_keys` only, with a number for `key` and `account`",
        ));
    };
    let by = grouping(query.by.as_deref().unwrap_or("key"))
        .ok_or_else(|| ApiError::invalid(format!("`by` (--by) {GROUPINGS}")))?;
    let then = match query.then.as_deref() {
        None => None,
        Some(name) => Some(grouping(name).filter(|then| *then != by).ok_or_else(|| {
            let message = format!("`then` (--then) {GROUPINGS}, and not what `by` is");
            ApiError::invalid(message)
        })?),
    };
    let span = span(query.since.as_deref().unwrap_or(DEFAULT_SINCE))?;
    let project = match &query.project {
        Some(name) => Some(requests::project(&state, name).await?),
        None => None,
    };
    let of = ReportOf {
        key: query.key,
        project,
        account: query.account,
        provider: query.provider,
        model: query.model,
        live_keys: query.live_keys,
    };
    let rows = state.store.usage(by, then, since(&state, span), of).await?;
    Ok(Json(rows.into_iter().map(usage_row).collect()))
}

/// How long usage is kept, of which `/usage` itself cannot tell: its answer is a
/// list that older commands read.
#[derive(Serialize, Deserialize)]
pub struct Kept {
    /// `None` when it is kept for good.
    pub days: Option<u64>,
}

pub(super) async fn kept(State(state): State<AppState>) -> Json<Kept> {
    let days = state.config.ledger.keep_days;
    Json(Kept { days })
}

/// What each group used over time.
pub(crate) struct History {
    /// When each step starts, the last being the one that holds now.
    pub starts: Vec<SystemTime>,
    /// In the order of their names.
    pub groups: Vec<GroupHistory>,
}

pub(crate) struct GroupHistory {
    /// The sum of `steps`, so that the two cannot disagree.
    pub total: UsageRow,
    /// One for each start.
    pub steps: Vec<UsageRow>,
}

/// The last `count` steps, whole ones but for the last; of the keys of
/// `project` when it is given.
pub(crate) async fn usage_history(
    state: &AppState,
    by: GroupBy,
    project: Option<i64>,
    step: Step,
    count: u32,
) -> Result<History, ApiError> {
    let length = step.length();
    let now = state.clock.now().duration_since(UNIX_EPOCH);
    let now = now.unwrap_or_default().as_secs() / length.as_secs();
    let first = now.saturating_sub(u64::from(count.saturating_sub(1)));
    let start = |nth: u64| UNIX_EPOCH + Duration::from_secs(nth * length.as_secs());
    let starts: Vec<SystemTime> = (first..=now).map(start).collect();
    let rows = state.store.history(by, start(first), step, project).await?;

    let mut groups: Vec<GroupHistory> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    for StepRow { start, row } in rows {
        // One made after `now` was read, or by an instance whose clock is
        // ahead, is in the step that is not over.
        let at = starts.iter().rposition(|step| *step <= start);
        let at = at.unwrap_or_default();
        let used = usage_row(row);
        let found = *known.entry(used.group.clone()).or_insert_with(|| {
            groups.push(GroupHistory::empty(&used.group, starts.len()));
            groups.len() - 1
        });
        let group = &mut groups[found];
        group.total.add(&used);
        group.steps[at].add(&used);
    }
    Ok(History { starts, groups })
}

impl History {
    /// What all groups used in each step.
    pub fn all(&self) -> Vec<UsageRow> {
        let mut all: Vec<UsageRow> = self.starts.iter().map(|_| UsageRow::default()).collect();
        for group in &self.groups {
            for (all, step) in all.iter_mut().zip(&group.steps) {
                all.add(step);
            }
        }
        all
    }
}

impl GroupHistory {
    fn empty(group: &str, steps: usize) -> GroupHistory {
        GroupHistory {
            total: UsageRow {
                group: group.to_string(),
                ..UsageRow::default()
            },
            // Without the name, which there would be many copies of.
            steps: (0..steps).map(|_| UsageRow::default()).collect(),
        }
    }
}

impl UsageRow {
    pub(crate) fn add(&mut self, other: &UsageRow) {
        self.requests = self.requests.saturating_add(other.requests);
        self.tokens = self.tokens.saturating_add(other.tokens);
        self.cost_usd += other.cost_usd;
        self.unknown_usage = self.unknown_usage.saturating_add(other.unknown_usage);
        self.counted = self.counted.saturating_add(other.counted);
        self.unpriced = self.unpriced.saturating_add(other.unpriced);
    }
}

fn since(state: &AppState, span: Duration) -> SystemTime {
    state.clock.now().checked_sub(span).unwrap_or(UNIX_EPOCH)
}

fn usage_row(row: ReportRow) -> UsageRow {
    UsageRow {
        group: row.group,
        then: row.then,
        requests: row.totals.requests,
        tokens: row.totals.tokens,
        cost_usd: row.totals.cost_usd,
        unknown_usage: row.unknown_usage,
        counted: row.counted,
        unpriced: row.unpriced,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SinceQuery {
    pub since: Option<String>,
}

/// `<n>h` or `<n>d`, with n from 1 to 3660.
pub(crate) fn span(since: &str) -> Result<Duration, ApiError> {
    let parts = since
        .strip_suffix('h')
        .map(|n| (n, HOUR_SECS))
        .or_else(|| since.strip_suffix('d').map(|n| (n, DAY_SECS)));
    parts
        .filter(|(n, _)| n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|(n, unit)| Some((n.parse::<u64>().ok()?, unit)))
        .filter(|(n, _)| (1..=SINCE_MAX).contains(n))
        .map(|(n, unit)| Duration::from_secs(n * unit))
        .ok_or_else(|| {
            ApiError::invalid("`since` (--since) must be <n>h or <n>d, with n from 1 to 3660")
        })
}
