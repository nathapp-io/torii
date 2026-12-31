//! Who was refused, why and how often.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::ApiError;
use super::report::{DEFAULT_SINCE, span};
use crate::AppState;
use crate::calendar::rfc3339;
use crate::refusals::Refused;

#[derive(Serialize, Deserialize)]
pub struct RefusedRow {
    /// `None` for all keys that are not known.
    pub key_id: Option<i64>,
    /// Its label; `None` too for a deleted one.
    pub key: Option<String>,
    pub reason: String,
    pub count: u64,
    /// The start of the last hour in which there was one, in RFC 3339.
    pub last_hour: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SinceQuery {
    since: Option<String>,
}

/// The most refused first.
pub(super) async fn list(
    State(state): State<AppState>,
    query: Result<Query<SinceQuery>, QueryRejection>,
) -> Result<Json<Vec<RefusedRow>>, ApiError> {
    let Ok(Query(query)) = query else {
        return Err(ApiError::invalid("the query may hold `since` only"));
    };
    let span = span(query.since.as_deref().unwrap_or(DEFAULT_SINCE))?;
    let refused = refused_since(&state, span).await?;
    let mut sums: BTreeMap<_, (u64, SystemTime)> = BTreeMap::new();
    for row in refused {
        let sum = sums
            .entry((row.key_id, row.reason))
            .or_insert((0, UNIX_EPOCH));
        *sum = (sum.0 + row.count, sum.1.max(row.hour));
    }
    let keys = state.store.key_listing().await?;
    let label = |id| keys.iter().find(|key| key.id == id).map(|key| &key.label);
    let mut rows: Vec<RefusedRow> = sums
        .into_iter()
        .map(|((key_id, reason), (count, last))| RefusedRow {
            key_id,
            key: key_id.and_then(label).cloned(),
            reason: reason.name().to_string(),
            count,
            last_hour: rfc3339(last),
        })
        .collect();
    rows.sort_by_key(|row| Reverse(row.count));
    Ok(Json(rows))
}

/// By hour, from the hour that `span` before now is in.
pub(crate) async fn refused_since(
    state: &AppState,
    span: Duration,
) -> Result<Vec<Refused>, ApiError> {
    let since = state.clock.now().checked_sub(span).unwrap_or(UNIX_EPOCH);
    Ok(state.refusals.since(&state.store, since).await?)
}
