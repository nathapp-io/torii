//! What the accounts are doing now, and what has been used.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Json;
use serde::Deserialize;

use super::{ApiError, StatusRow, UsageRow, accounts};
use crate::AppState;
use crate::limits::{Window, window_start};
use crate::pool::SETTLE_WAIT;
use crate::store::{GroupBy, ReportRow, Totals};

const DEFAULT_SINCE: &str = "24h";
const SINCE_MAX: u64 = 3660;
const HOUR_SECS: u64 = 3600;
const DAY_SECS: u64 = 86_400;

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
    since: Option<String>,
}

pub(super) async fn usage(
    State(state): State<AppState>,
    query: Result<Query<UsageQuery>, QueryRejection>,
) -> Result<Json<Vec<UsageRow>>, ApiError> {
    let Ok(Query(query)) = query else {
        return Err(ApiError::invalid(
            "the query may hold `by` and `since` only",
        ));
    };
    let by = match query.by.as_deref() {
        None | Some("key") => GroupBy::Key,
        Some("provider") => GroupBy::Provider,
        Some("account") => GroupBy::Account,
        Some("model") => GroupBy::Model,
        Some("tag") => GroupBy::Tag,
        Some("project") => GroupBy::Project,
        Some(_) => {
            let message = "`by` (--by) must be key, project, provider, account, model or tag";
            return Err(ApiError::invalid(message));
        }
    };
    let span = span(query.since.as_deref().unwrap_or(DEFAULT_SINCE))?;
    usage_by(&state, by, span).await.map(Json)
}

/// The totals of the time up to now that `span` covers.
pub(crate) async fn usage_by(
    state: &AppState,
    by: GroupBy,
    span: Duration,
) -> Result<Vec<UsageRow>, ApiError> {
    let rows = state.store.report(by, since(state, span)).await?;
    Ok(usage_rows(rows))
}

/// `usage_by` model, of the keys of one project.
pub(crate) async fn project_models(
    state: &AppState,
    project_id: i64,
    span: Duration,
) -> Result<Vec<UsageRow>, ApiError> {
    let since = since(state, span);
    let rows = state.store.report_models_of(project_id, since).await?;
    Ok(usage_rows(rows))
}

fn since(state: &AppState, span: Duration) -> SystemTime {
    state.clock.now().checked_sub(span).unwrap_or(UNIX_EPOCH)
}

fn usage_rows(rows: Vec<ReportRow>) -> Vec<UsageRow> {
    let rows = rows.into_iter().map(|row| UsageRow {
        group: row.group,
        requests: row.totals.requests,
        tokens: row.totals.tokens,
        cost_usd: row.totals.cost_usd,
        unknown_usage: row.totals.unknown_usage,
        counted: row.counted,
        unpriced: row.unpriced,
    });
    rows.collect()
}

/// `<n>h` or `<n>d`, with n from 1 to 3660.
fn span(since: &str) -> Result<Duration, ApiError> {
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
