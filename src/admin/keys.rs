//! Gateway keys and their limits. The handlers call functions that hold the
//! rules and are told who asks, for the one log line of each change.

use std::collections::HashMap;
use std::time::SystemTime;

use axum::extract::{Path, State};
use axum::response::Json;

use super::rules::{
    NOTHING_TO_CHANGE, configured, expiry, limit_rules, providers_change, reachable, shown_limits,
    shown_providers, warnings,
};
use super::{
    ApiError, BY_CLI, CreatedKey, Done, Input, KeyEdit, KeyInfo, NewKey, NewLimits, Uncounted,
    Warnings, check_name, finished, id, stopped,
};
use crate::AppState;
use crate::calendar::rfc3339;
use crate::store::{DEFAULT_PROJECT, KeyChange, KeyTimes, Scope, Store, StoreError};

const NO_SUCH_KEY: &str = "no such key";
const EXPIRED: &str = "the key has expired, so it does not work until `torii key edit <id>` gives \
                       it a later --expires or --no-expiry";

pub(super) async fn create(
    State(state): State<AppState>,
    Input(new): Input<NewKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    create_key(&state, new, None, BY_CLI).await.map(Json)
}

pub(crate) async fn create_key(
    state: &AppState,
    new: NewKey,
    expected: Option<i64>,
    by: &'static str,
) -> Result<CreatedKey, ApiError> {
    check_name("label", &new.label)?;
    configured(&state.config, new.providers.as_deref())?;
    let rules = limit_rules(&new.limits)?;
    let now = state.clock.now();
    let expires = new.expires.as_deref().map(|text| expiry(text, now));
    let times = KeyTimes {
        created: Some(now),
        expires: expires.transpose()?,
    };
    let state = state.clone();
    finished(async move {
        let providers = new.providers.as_deref();
        let project = new.project.as_deref().unwrap_or(DEFAULT_PROJECT);
        // Read before the key is made, so that it is not made and then lost.
        let allowed = project_providers(&state, project).await?;
        let (key, plain) = state
            .store
            .create_key_if(project, expected, &new.label, providers, &rules, times)
            .await?;
        tracing::info!(key_id = key.id, by, "key created");
        let allowed = reachable(providers, allowed);
        Ok(CreatedKey {
            id: key.id,
            key: plain,
            warnings: warnings(&state, allowed.as_deref(), &rules).await,
        })
    })
    .await
}

/// The project's providers; `None`, for any, also when they cannot be read.
pub(super) async fn project_providers(
    state: &AppState,
    name: &str,
) -> Result<Option<Vec<String>>, StoreError> {
    let projects = state.store.project_listing().await?;
    let found = projects.into_iter().find(|project| project.name == name);
    Ok(found.and_then(|project| project.providers.ok().flatten()))
}

pub(super) async fn list(State(state): State<AppState>) -> Result<Json<Vec<KeyInfo>>, ApiError> {
    let mut listed = keys(&state).await?;
    // Only this listing reads the ledger for what is stopped now.
    let stopped = stopped(&state, &listed, &[]).await?;
    let used = last_used(&state).await?;
    for key in &mut listed {
        key.last_used = used.get(&key.id).copied().map(rfc3339);
        key.stopped_until = stopped
            .get(&Scope::Key(key.id))
            .map(|stop| stop.until.clone());
    }
    Ok(Json(listed))
}

/// When the last request of each key came that was not refused. A key without one, or that
/// is deleted, is left out.
pub(crate) async fn last_used(state: &AppState) -> Result<HashMap<i64, SystemTime>, ApiError> {
    Ok(state.store.last_used().await?)
}

/// The keys that are not deleted.
pub(crate) async fn keys(state: &AppState) -> Result<Vec<KeyInfo>, ApiError> {
    let mut listed = Vec::new();
    let now = state.clock.now();
    for key in state.store.key_listing().await? {
        let uncounted = Uncounted::of(key.uncounted_since);
        listed.push(KeyInfo {
            snapshot: key.snapshot,
            id: key.id,
            label: key.label,
            providers: shown_providers(key.providers),
            enabled: key.enabled,
            limits: shown_limits(key.limits),
            project: key.project,
            uncounted,
            stopped_until: None,
            parallel: key.parallel,
            created_at: key.created_at.map(rfc3339),
            expires_at: key.expires_at.map(rfc3339),
            expired: key.expires_at.is_some_and(|at| at <= now),
            last_used: None,
            uncounted_since: key.uncounted_since,
            created: key.created_at,
            expires: key.expires_at,
        });
    }
    Ok(listed)
}

pub(super) async fn edit(
    State(state): State<AppState>,
    path: Path<String>,
    Input(edit): Input<KeyEdit>,
) -> Result<Json<Done>, ApiError> {
    edit_key(&state, id(path, NO_SUCH_KEY)?, edit, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(crate) async fn edit_key(
    state: &AppState,
    id: i64,
    edit: KeyEdit,
    by: &'static str,
) -> Result<(), ApiError> {
    let change = key_change(state, edit)?;
    let store = state.store.clone();
    finished(async move {
        store.edit_key(id, change).await?;
        tracing::info!(key_id = id, by, "key changed");
        Ok(())
    })
    .await
}

fn key_change(state: &AppState, edit: KeyEdit) -> Result<KeyChange, ApiError> {
    if let Some(label) = &edit.label {
        check_name("label", label)?;
    }
    let change = KeyChange {
        label: edit.label,
        project: edit.project,
        providers: providers_change(&state.config, edit.providers, edit.all_providers)?,
        expires: match (edit.expires.as_deref(), edit.no_expiry) {
            (Some(_), true) => {
                let message = "`expires` and `no_expiry` cannot both be given";
                return Err(ApiError::invalid(message));
            }
            (Some(text), false) => Some(Some(expiry(text, state.clock.now())?)),
            (None, true) => Some(None),
            (None, false) => None,
        },
    };
    let nothing = change.label.is_none()
        && change.project.is_none()
        && change.providers.is_none()
        && change.expires.is_none();
    if nothing {
        return Err(ApiError::invalid(NOTHING_TO_CHANGE));
    }
    Ok(change)
}

/// A single task owns the complete save, even if the browser disconnects.
pub(crate) async fn save_key(
    state: &AppState,
    key: &KeyInfo,
    edit: Option<KeyEdit>,
    destination: i64,
    limits: Option<Vec<String>>,
) -> Result<Vec<String>, ApiError> {
    let old = key
        .snapshot
        .clone()
        .ok_or_else(|| ApiError::conflict("Cannot read the stored key settings"))?;
    let changed = edit.is_some();
    let change = edit
        .map(|edit| key_change(state, edit))
        .transpose()?
        .unwrap_or_default();
    let rules = limits.as_deref().map(limit_rules).transpose()?;
    let project = change
        .project
        .clone()
        .unwrap_or_else(|| key.project.clone());
    let own = match &change.providers {
        Some(crate::store::Providers::Only(list)) => Some(list.clone()),
        Some(crate::store::Providers::All) => None,
        None => key.providers.clone(),
    };
    let state = state.clone();
    finished(async move {
        let id = old.id;
        let allowed = if rules.is_some() {
            project_providers(&state, &project).await?
        } else {
            None
        };
        state
            .store
            .save_key(old, change, destination, rules.as_deref())
            .await?;
        if changed {
            tracing::info!(key_id = id, by = super::BY_UI, "key changed");
        }
        if let Some(rules) = rules {
            tracing::info!(key_id = id, by = super::BY_UI, "key limits set");
            let allowed = reachable(own.as_deref(), allowed);
            return Ok(warnings(&state, allowed.as_deref(), &rules).await);
        }
        Ok(Vec::new())
    })
    .await
}

/// The one reply that carries the new key.
pub(super) async fn replace(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<CreatedKey>, ApiError> {
    replace_key(&state, id(path, NO_SUCH_KEY)?, BY_CLI)
        .await
        .map(Json)
}

pub(crate) async fn replace_key(
    state: &AppState,
    id: i64,
    by: &'static str,
) -> Result<CreatedKey, ApiError> {
    let store = state.store.clone();
    let now = state.clock.now();
    // The old key is dead once this is made, whether or not the new one
    // reaches anyone: the line must be there.
    finished(async move {
        let key = store.replace_key(id).await?;
        tracing::info!(key_id = id, by, "key replaced");
        Ok(CreatedKey {
            id,
            key,
            warnings: expiry_warning(&store, id, now).await,
        })
    })
    .await
}

/// `EXPIRED` for a key that has. The change is made by now, so a listing that
/// cannot be read is no failure.
async fn expiry_warning(store: &Store, id: i64, now: SystemTime) -> Vec<String> {
    let keys = store.key_listing().await.unwrap_or_default();
    let found = keys.into_iter().find(|key| key.id == id);
    let expired = found
        .and_then(|key| key.expires_at)
        .is_some_and(|at| at <= now);
    expired.then(|| EXPIRED.to_string()).into_iter().collect()
}

pub(super) async fn delete(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    delete_key(&state, id(path, NO_SUCH_KEY)?, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(crate) async fn delete_key(
    state: &AppState,
    id: i64,
    by: &'static str,
) -> Result<(), ApiError> {
    let store = state.store.clone();
    finished(async move {
        store.delete_key(id).await?;
        tracing::info!(key_id = id, by, "key deleted");
        Ok(())
    })
    .await
}

pub(super) async fn enable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Warnings>, ApiError> {
    let warnings = set_key_enabled(&state, id(path, NO_SUCH_KEY)?, true, BY_CLI).await?;
    Ok(Json(Warnings { warnings }))
}

pub(super) async fn disable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    set_key_enabled(&state, id(path, NO_SUCH_KEY)?, false, BY_CLI).await?;
    Ok(Json(Done {}))
}

/// Returns what keeps the key from working all the same.
pub(crate) async fn set_key_enabled(
    state: &AppState,
    id: i64,
    enabled: bool,
    by: &'static str,
) -> Result<Vec<String>, ApiError> {
    let store = state.store.clone();
    let now = state.clock.now();
    finished(async move {
        if !store.set_key_enabled(id, enabled).await? {
            return Err(StoreError::NoSuchKey.into());
        }
        if enabled {
            tracing::info!(key_id = id, by, "key enabled");
        } else {
            tracing::info!(key_id = id, by, "key disabled");
            return Ok(Vec::new());
        }
        Ok(expiry_warning(&store, id, now).await)
    })
    .await
}

pub(super) async fn set_limits(
    State(state): State<AppState>,
    path: Path<String>,
    Input(new): Input<NewLimits>,
) -> Result<Json<Warnings>, ApiError> {
    let id = id(path, NO_SUCH_KEY)?;
    let warnings = set_key_limits(&state, id, &new.limits, BY_CLI).await?;
    Ok(Json(Warnings { warnings }))
}

/// Returns the warnings about the new rules.
pub(crate) async fn set_key_limits(
    state: &AppState,
    id: i64,
    texts: &[String],
    by: &'static str,
) -> Result<Vec<String>, ApiError> {
    let rules = limit_rules(texts)?;
    let state = state.clone();
    finished(async move {
        let keys = state.store.key_listing().await?;
        let found = keys.into_iter().find(|key| key.id == id);
        let key = found.ok_or(StoreError::NoSuchKey)?;
        let allowed = project_providers(&state, &key.project).await?;
        if !state.store.set_key_limits(id, &rules).await? {
            return Err(StoreError::NoSuchKey.into());
        }
        tracing::info!(key_id = id, by, "key limits set");
        // With a list that cannot be read, any provider may be meant.
        let own = key.providers.ok().flatten();
        let allowed = reachable(own.as_deref(), allowed);
        Ok(warnings(&state, allowed.as_deref(), &rules).await)
    })
    .await
}
