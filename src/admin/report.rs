//! What the accounts are doing now, and what has been used.

use std::collections::HashMap;
use std::time::{Duration, UNIX_EPOCH};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Json;
use serde::Deserialize;

use super::{ApiError, StatusRow, UsageRow, accounts};
use crate::AppState;
use crate::limits::{Window, window_start};
use crate::store::GroupBy;

const DEFAULT_SINCE: &str = "24h";
const SINCE_MAX: u64 = 3660;
const HOUR_SECS: u64 = 3600;
const DAY_SECS: u64 = 86_400;

pub(super) async fn status(
    State(state): State<AppState>,
) -> Result<Json<Vec<StatusRow>>, ApiError> {
    let today = window_start(Window::Day, state.clock.now());
    let used: HashMap<String, _> = state
        .store
        .report(GroupBy::Account, today)
        .await?
        .into_iter()
        .map(|row| (row.group, row.totals))
        .collect();
    let bound = state.pool.session_counts();
    let mut rows = Vec::new();
    for account in state.store.list_accounts(None).await? {
        let totals = used.get(&format!("{}/{}", account.provider, account.name));
        rows.push(StatusRow {
            requests: totals.map_or(0, |t| t.requests),
            tokens: totals.map_or(0, |t| t.tokens),
            sessions: bound.get(&account.id).copied().unwrap_or(0),
            account: accounts::info(&state, account).await?,
        });
    }
    Ok(Json(rows))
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
    let since = state.clock.now().checked_sub(span).unwrap_or(UNIX_EPOCH);
    let rows = state.store.report(by, since).await?.into_iter();
    let rows = rows.map(|row| UsageRow {
        group: row.group,
        requests: row.totals.requests,
        tokens: row.totals.tokens,
        cost_usd: row.totals.cost_usd,
        unknown_usage: row.totals.unknown_usage,
    });
    Ok(Json(rows.collect()))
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
