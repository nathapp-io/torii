//! Gateway keys and their limits.

use axum::extract::{Path, State};
use axum::response::Json;

use super::{
    ApiError, CreatedKey, Done, Input, KeyInfo, NewKey, NewLimits, Warnings, check_name, id,
};
use crate::AppState;
use crate::limits::{self, LimitRule, Metric, parse_rule};
use crate::store::StoreError;

const NO_SUCH_KEY: &str = "no such key";
const UNDER_COUNT: &str = "a token or cost limit can under-count when a provider reports no \
                           usage; add a requests limit";

pub(super) async fn create(
    State(state): State<AppState>,
    Input(new): Input<NewKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    check_name("label", &new.label)?;
    let providers = new.providers.as_deref();
    let unknown = |name: &String| !state.config.providers.contains_key(name);
    if providers.is_some_and(|list| list.iter().any(unknown)) {
        return Err(ApiError::invalid(
            "`providers` names a provider that is not configured",
        ));
    }
    let rules = rules(&new.limits)?;
    let (key, plain) = state
        .store
        .create_key_with_limits(&new.label, providers, &rules)
        .await?;
    Ok(Json(CreatedKey {
        id: key.id,
        key: plain,
        warnings: warnings(&state, providers, &rules),
    }))
}

pub(super) async fn list(State(state): State<AppState>) -> Result<Json<Vec<KeyInfo>>, ApiError> {
    let mut listed = Vec::new();
    for key in state.store.list_keys().await? {
        let limits = match state.store.key_limits(key.id).await {
            Ok(rules) => rules.iter().map(LimitRule::as_argument).collect(),
            // The list must still show the key, so the operator can repair it.
            Err(StoreError::LimitList) => vec!["unreadable".to_string()],
            Err(error) => return Err(error.into()),
        };
        listed.push(KeyInfo {
            id: key.id,
            label: key.label,
            providers: key.providers,
            enabled: key.enabled,
            limits,
        });
    }
    Ok(Json(listed))
}

pub(super) async fn enable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    set_enabled(&state, path, true).await
}

pub(super) async fn disable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    set_enabled(&state, path, false).await
}

async fn set_enabled(
    state: &AppState,
    path: Path<String>,
    enabled: bool,
) -> Result<Json<Done>, ApiError> {
    let found = state
        .store
        .set_key_enabled(id(path, NO_SUCH_KEY)?, enabled)
        .await?;
    found
        .then_some(Json(Done {}))
        .ok_or_else(|| ApiError::not_found(NO_SUCH_KEY))
}

pub(super) async fn set_limits(
    State(state): State<AppState>,
    path: Path<String>,
    Input(new): Input<NewLimits>,
) -> Result<Json<Warnings>, ApiError> {
    let id = id(path, NO_SUCH_KEY)?;
    let rules = rules(&new.limits)?;
    let missing = || ApiError::not_found(NO_SUCH_KEY);
    let keys = state.store.list_keys().await?;
    let key = keys.iter().find(|key| key.id == id).ok_or_else(missing)?;
    if !state.store.set_key_limits(id, &rules).await? {
        return Err(missing());
    }
    Ok(Json(Warnings {
        warnings: warnings(&state, key.providers.as_deref(), &rules),
    }))
}

fn rules(texts: &[String]) -> Result<Vec<LimitRule>, ApiError> {
    let rules = texts
        .iter()
        .map(|text| parse_rule(text))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| ApiError::invalid(format!("`limits`: {error}")))?;
    if !limits::valid(&rules) {
        let message = "`limits` may hold one rule for each window and metric";
        return Err(ApiError::invalid(message));
    }
    Ok(rules)
}

/// What could make these rules count less than the operator expects.
fn warnings(state: &AppState, allowed: Option<&[String]>, rules: &[LimitRule]) -> Vec<String> {
    let has = |metric| rules.iter().any(|rule| rule.metric == metric);
    let mut warnings = Vec::new();
    if (has(Metric::Tokens) || has(Metric::CostUsd)) && !has(Metric::Requests) {
        warnings.push(UNDER_COUNT.to_string());
    }
    if has(Metric::CostUsd) {
        let unpriced = state.config.providers.values().filter(|provider| {
            let reachable = allowed.is_none_or(|list| list.contains(&provider.id));
            reachable && provider.prices.is_empty()
        });
        warnings.extend(unpriced.map(|provider| {
            format!(
                "provider {} has no prices configured, so its usage will not count toward a \
                 cost limit",
                provider.id
            )
        }));
    }
    warnings
}
