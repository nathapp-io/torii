//! The setting that stops a key, or a project's keys, when one of their
//! requests could not be counted: the routes that change it, what setting
//! `refuse` warns about, and what is stopped now.

use std::collections::HashMap;
use std::time::SystemTime;

use axum::extract::{Path, State};
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::keys::project_providers;
use super::rules::{reachable, unpriced};
use super::{ApiError, BY_CLI, Input, KeyInfo, ProjectInfo, Warnings, finished, id};
use crate::AppState;
use crate::calendar;
use crate::limits::{self, Lacked, LimitRule, Metric, Stop, Watched, parse_rule, window_end};
use crate::store::{Scope, StoreError};

const NO_SUCH_KEY: &str = "no such key";
const NO_COUNTED_LIMIT: &str = "there is no token or cost limit here, so nothing will be refused";

/// Whether a scope's uncounted requests stop it.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Uncounted {
    #[default]
    Allow,
    Refuse,
}

impl Uncounted {
    /// The setting a stored `uncounted_since` stands for.
    pub(crate) fn of(since: Option<SystemTime>) -> Uncounted {
        match since {
            Some(_) => Uncounted::Refuse,
            None => Uncounted::Allow,
        }
    }

    /// The time to store: `refuse` starts now, so that earlier requests do not
    /// matter, and `allow` clears it.
    fn since(self, state: &AppState) -> Option<SystemTime> {
        match self {
            Uncounted::Allow => None,
            Uncounted::Refuse => Some(state.clock.now()),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewUncounted {
    pub uncounted: Uncounted,
}

pub(super) async fn set_key(
    State(state): State<AppState>,
    path: Path<String>,
    Input(new): Input<NewUncounted>,
) -> Result<Json<Warnings>, ApiError> {
    let id = id(path, NO_SUCH_KEY)?;
    let warnings = set_key_uncounted(&state, id, new.uncounted, BY_CLI).await?;
    Ok(Json(Warnings { warnings }))
}

/// Returns the warnings about setting `refuse`.
pub(crate) async fn set_key_uncounted(
    state: &AppState,
    id: i64,
    setting: Uncounted,
    by: &'static str,
) -> Result<Vec<String>, ApiError> {
    let state = state.clone();
    finished(async move {
        let keys = state.store.key_listing().await?;
        let found = keys.into_iter().find(|key| key.id == id);
        let key = found.ok_or(StoreError::NoSuchKey)?;
        // Resolve warning-only reads before changing state. Allow needs none.
        let allowed = if setting == Uncounted::Refuse {
            project_providers(&state, &key.project).await?
        } else {
            None
        };
        let since = setting.since(&state);
        if !state.store.set_key_uncounted(id, since).await? {
            return Err(StoreError::NoSuchKey.into());
        }
        tracing::info!(
            key_id = id,
            refuse = since.is_some(),
            by,
            "key uncounted set"
        );
        // With a list that cannot be read, any provider may be meant.
        let own = key.providers.ok().flatten();
        let allowed = reachable(own.as_deref(), allowed);
        Ok(warnings_for(&state, allowed.as_deref(), key.limits, setting).await)
    })
    .await
}

pub(super) async fn set_project(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Input(new): Input<NewUncounted>,
) -> Result<Json<Warnings>, ApiError> {
    let warnings = set_project_uncounted(&state, &name, new.uncounted, BY_CLI).await?;
    Ok(Json(Warnings { warnings }))
}

/// Returns the warnings about setting `refuse`.
pub(crate) async fn set_project_uncounted(
    state: &AppState,
    name: &str,
    setting: Uncounted,
    by: &'static str,
) -> Result<Vec<String>, ApiError> {
    let (state, name) = (state.clone(), name.to_string());
    finished(async move {
        let projects = state.store.project_listing().await?;
        let found = projects.into_iter().find(|project| project.name == name);
        let project = found.ok_or(StoreError::NoSuchProject)?;
        let since = setting.since(&state);
        let id = state.store.set_project_uncounted(&name, since).await?;
        tracing::info!(
            project_id = id,
            refuse = since.is_some(),
            by,
            "project uncounted set"
        );
        // With a list that cannot be read, any provider may be meant.
        let allowed = project.providers.ok().flatten();
        Ok(warnings_for(&state, allowed.as_deref(), project.limits, setting).await)
    })
    .await
}

/// What the new setting warns about: nothing when it allows, and nothing when
/// the rules cannot be read, which the listings already say.
async fn warnings_for(
    state: &AppState,
    allowed: Option<&[String]>,
    rules: Result<Vec<LimitRule>, StoreError>,
    setting: Uncounted,
) -> Vec<String> {
    let Ok(rules) = rules else {
        return Vec::new();
    };
    if setting == Uncounted::Allow {
        return Vec::new();
    }
    let has = |metric| rules.iter().any(|rule| rule.metric == metric);
    let mut warnings = Vec::new();
    if !has(Metric::Tokens) && !has(Metric::CostUsd) {
        warnings.push(NO_COUNTED_LIMIT.to_string());
    }
    if has(Metric::CostUsd) {
        for provider in unpriced(state, allowed).await {
            warnings.push(format!(
                "provider {provider} has no prices configured, so a request to it stops \
                 requests here unless its reply says what was billed"
            ));
        }
    }
    warnings
}

/// A key or project that its own setting stops now.
pub(crate) struct Stopped {
    /// The end of the rule's window, in RFC 3339.
    pub until: String,
    pub lacked: Lacked,
}

/// Each key and project that its own setting stops now.
pub(crate) async fn stopped(
    state: &AppState,
    keys: &[KeyInfo],
    projects: &[ProjectInfo],
) -> Result<HashMap<Scope, Stopped>, ApiError> {
    let now = state.clock.now();
    // Each scope's parsed rules, kept beside it so that its watch can borrow.
    let mut parsed: Vec<(Scope, SystemTime, Vec<LimitRule>)> = Vec::new();
    for key in keys {
        let rules = rules_of(&key.limits);
        if let (Uncounted::Refuse, Some(since), Some(rules)) =
            (key.uncounted, key.uncounted_since, rules)
        {
            parsed.push((Scope::Key(key.id), since, rules));
        }
    }
    for project in projects {
        let rules = rules_of(&project.limits);
        if let (Uncounted::Refuse, Some(since), Some(rules)) =
            (project.uncounted, project.uncounted_since, rules)
        {
            parsed.push((Scope::Project(project.id), since, rules));
        }
    }
    let watched: Vec<Watched> = parsed
        .iter()
        .map(|(scope, since, rules)| Watched {
            scope: *scope,
            rules,
            since: *since,
        })
        .collect();
    let stopped = limits::stops(&state.store, &watched, now).await?;
    let mut until = HashMap::new();
    for (watch, stop) in watched.iter().zip(stopped) {
        if let Some(Stop { rule, lacked }) = stop {
            let ends = calendar::rfc3339(window_end(rule.window, now));
            until.insert(
                watch.scope,
                Stopped {
                    until: ends,
                    lacked,
                },
            );
        }
    }
    Ok(until)
}

/// The rules a listing shows; `None` when they cannot be read.
fn rules_of(texts: &[String]) -> Option<Vec<LimitRule>> {
    texts.iter().map(|text| parse_rule(text).ok()).collect()
}
