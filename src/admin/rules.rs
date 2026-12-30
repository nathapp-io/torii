//! The rules that keys and projects share.

use super::ApiError;
use crate::AppState;
use crate::config::{Config, ProviderConfig};
use crate::limits::{self, LimitRule, Metric, parse_rule};
use crate::store::Providers;

const UNDER_COUNT: &str = "a token or cost limit can under-count when a provider reports no \
                           usage; add a requests limit";

/// What an edit that names nothing is told.
pub(super) const NOTHING_TO_CHANGE: &str = "nothing to change";

/// The providers a key can reach: those that its own list and its project's
/// both allow. `None` is all of them.
pub(super) fn reachable(
    key: Option<&[String]>,
    project: Option<Vec<String>>,
) -> Option<Vec<String>> {
    let Some(key) = key else {
        return project;
    };
    let allowed = |name: &&String| project.as_ref().is_none_or(|list| list.contains(name));
    Some(key.iter().filter(allowed).cloned().collect())
}

/// Refuses a list that names a provider the config does not.
pub(super) fn configured(config: &Config, list: Option<&[String]>) -> Result<(), ApiError> {
    let unknown = |name: &String| !config.providers.contains_key(name);
    if list.is_some_and(|list| list.iter().any(unknown)) {
        return Err(ApiError::invalid(
            "`providers` names a provider that is not configured",
        ));
    }
    Ok(())
}

/// What an edit does to a provider list: nothing when neither is given.
pub(super) fn providers_change(
    config: &Config,
    providers: Option<Vec<String>>,
    all: bool,
) -> Result<Option<Providers>, ApiError> {
    configured(config, providers.as_deref())?;
    match (providers, all) {
        (Some(_), true) => Err(ApiError::invalid(
            "`providers` and `all_providers` cannot both be given",
        )),
        (Some(only), false) => Ok(Some(Providers::Only(only))),
        (None, true) => Ok(Some(Providers::All)),
        (None, false) => Ok(None),
    }
}

pub(super) fn limit_rules(texts: &[String]) -> Result<Vec<LimitRule>, ApiError> {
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

/// What could make these rules count less than the operator expects, for
/// requests to the `allowed` providers; `None` is all of them.
pub(super) async fn warnings(
    state: &AppState,
    allowed: Option<&[String]>,
    rules: &[LimitRule],
) -> Vec<String> {
    let has = |metric| rules.iter().any(|rule| rule.metric == metric);
    let mut warnings = Vec::new();
    if (has(Metric::Tokens) || has(Metric::CostUsd)) && !has(Metric::Requests) {
        warnings.push(UNDER_COUNT.to_string());
    }
    if has(Metric::CostUsd) {
        for id in unpriced(state, allowed).await {
            warnings.push(format!(
                "provider {id} has no prices configured, so its usage will not count toward a \
                 cost limit, except for replies that say what was billed"
            ));
        }
    }
    warnings
}

/// The providers among `allowed` that it can reach and that have no prices
/// configured; `None` is all of them.
pub(super) async fn unpriced(state: &AppState, allowed: Option<&[String]>) -> Vec<String> {
    let mut found = Vec::new();
    for provider in state.config.providers.values() {
        let reachable = allowed.is_none_or(|list| list.contains(&provider.id));
        if !reachable || !provider.prices.is_empty() {
            continue;
        }
        if allowed.is_none() && unused(state, provider).await {
            continue;
        }
        found.push(provider.id.clone());
    }
    found
}

/// Whether this is a built-in provider without an account, which the operator
/// may not know of. One that cannot be looked up counts as used.
async fn unused(state: &AppState, provider: &ProviderConfig) -> bool {
    provider.built_in
        && matches!(state.store.list_accounts(Some(&provider.id)).await, Ok(found) if found.is_empty())
}

/// A list as the listings give it; one that cannot be read is shown as that.
pub(super) fn shown_limits<E>(limits: Result<Vec<LimitRule>, E>) -> Vec<String> {
    match limits {
        Ok(rules) => rules.iter().map(LimitRule::as_argument).collect(),
        Err(_) => unreadable(),
    }
}

pub(super) fn shown_providers<E>(providers: Result<Option<Vec<String>>, E>) -> Option<Vec<String>> {
    providers.unwrap_or_else(|_| Some(unreadable()))
}

fn unreadable() -> Vec<String> {
    vec!["unreadable".to_string()]
}
