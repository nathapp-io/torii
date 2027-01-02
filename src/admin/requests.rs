//! Single requests, for the one that failed or cost too much.

use std::time::{Duration, UNIX_EPOCH};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::ApiError;
use super::report::{DAY_SECS, DEFAULT_SINCE, span};
use crate::AppState;
use crate::calendar::rfc3339;
use crate::store::{RequestFilter, RequestOf, RequestRow, StoreError};

const DEFAULT_LAST: u32 = 50;
const MAX_LAST: u32 = 1000;
/// How far back to look. SQLite has one connection, for which requests wait
/// while all rows of that time are looked at.
const MAX_DAYS: u64 = 90;

/// What is not known is `None`, and never 0.
#[derive(Serialize, Deserialize)]
pub struct RequestInfo {
    /// When it came, in RFC 3339.
    pub at: String,
    pub key: String,
    pub project: String,
    pub provider: String,
    pub account: Option<String>,
    pub model: Option<String>,
    pub tag: Option<String>,
    pub status: u16,
    pub latency_ms: u64,
    /// Whether the reply came to its end.
    pub completed: bool,
    pub tokens: Option<u64>,
    pub cost_usd: Option<f64>,
}

impl RequestInfo {
    /// Whether the reply was a good one that broke off. Of others the status
    /// says already that they failed.
    pub fn is_cut(&self) -> bool {
        !self.completed && self.status < 400
    }
}

impl From<RequestRow> for RequestInfo {
    fn from(row: RequestRow) -> RequestInfo {
        RequestInfo {
            at: rfc3339(row.at),
            key: row.key,
            project: row.project,
            provider: row.provider,
            account: row.account,
            model: row.model,
            tag: row.tag,
            status: row.status,
            latency_ms: row.latency_ms,
            completed: row.completed,
            tokens: row.tokens,
            cost_usd: row.cost_usd,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestQuery {
    key: Option<i64>,
    /// By name.
    project: Option<String>,
    account: Option<i64>,
    #[serde(default)]
    failed: bool,
    since: Option<String>,
    last: Option<u32>,
}

pub(super) async fn list(
    State(state): State<AppState>,
    query: Result<Query<RequestQuery>, QueryRejection>,
) -> Result<Json<Vec<RequestInfo>>, ApiError> {
    let Ok(Query(query)) = query else {
        return Err(ApiError::invalid(
            "the query may hold `key`, `project`, `account`, `failed`, `since` and `last` only",
        ));
    };
    let span = span(query.since.as_deref().unwrap_or(DEFAULT_SINCE))?;
    if span > Duration::from_secs(MAX_DAYS * DAY_SECS) {
        return Err(ApiError::invalid(format!(
            "`since` (--since) may go back at most {MAX_DAYS} days for single requests"
        )));
    }
    let last = query.last.unwrap_or(DEFAULT_LAST);
    if !(1..=MAX_LAST).contains(&last) {
        let message = format!("`last` (--last) must be 1 to {MAX_LAST}");
        return Err(ApiError::invalid(message));
    }
    let of = match (query.key, query.project, query.account) {
        (None, None, None) => None,
        (Some(id), None, None) => Some(RequestOf::Key(id)),
        (None, Some(name), None) => Some(RequestOf::Project(project(&state, &name).await?)),
        (None, None, Some(id)) => Some(RequestOf::Account(id)),
        _ => {
            return Err(ApiError::invalid(
                "only one of `key`, `project` and `account` can be asked for",
            ));
        }
    };
    let found = requests(&state, of, query.failed, span, last).await?;
    Ok(Json(found))
}

/// The id of the project of that name.
pub(super) async fn project(state: &AppState, name: &str) -> Result<i64, ApiError> {
    let projects = state.store.project_listing().await?;
    let found = projects.iter().find(|project| project.name == name);
    let project = found.ok_or(StoreError::NoSuchProject)?;
    Ok(project.id)
}

/// The newest `last` requests of the time up to now that `span` covers.
pub(crate) async fn requests(
    state: &AppState,
    of: Option<RequestOf>,
    failed: bool,
    span: Duration,
    last: u32,
) -> Result<Vec<RequestInfo>, ApiError> {
    let filter = RequestFilter {
        of,
        failed,
        since: state.clock.now().checked_sub(span).unwrap_or(UNIX_EPOCH),
        last,
    };
    let rows = state.store.requests(filter).await?;
    Ok(rows.into_iter().map(RequestInfo::from).collect())
}
