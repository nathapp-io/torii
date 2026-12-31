//! Gateway keys and their limits. The handlers call functions that hold the
//! rules and are told who asks, for the one log line of each change.

use axum::extract::{Path, State};
use axum::response::Json;

use super::rules::{
    NOTHING_TO_CHANGE, configured, limit_rules, providers_change, reachable, shown_limits,
    shown_providers, warnings,
};
use super::{
    ApiError, BY_CLI, CreatedKey, Done, Input, KeyEdit, KeyInfo, NewKey, NewLimits, Uncounted,
    Warnings, check_name, finished, id, stopped,
};
use crate::AppState;
use crate::store::{DEFAULT_PROJECT, KeyChange, Scope, StoreError};

const NO_SUCH_KEY: &str = "no such key";

pub(super) async fn create(
    State(state): State<AppState>,
    Input(new): Input<NewKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    create_key(&state, new, BY_CLI).await.map(Json)
}

pub(crate) async fn create_key(
    state: &AppState,
    new: NewKey,
    by: &'static str,
) -> Result<CreatedKey, ApiError> {
    check_name("label", &new.label)?;
    configured(&state.config, new.providers.as_deref())?;
    let rules = limit_rules(&new.limits)?;
    let state = state.clone();
    finished(async move {
        let providers = new.providers.as_deref();
        let project = new.project.as_deref().unwrap_or(DEFAULT_PROJECT);
        // Read before the key is made, so that it is not made and then lost.
        let allowed = project_providers(&state, project).await?;
        let (key, plain) = state
            .store
            .create_key_in(project, &new.label, providers, &rules)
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
    for key in &mut listed {
        key.stopped_until = stopped.get(&Scope::Key(key.id)).cloned();
    }
    Ok(Json(listed))
}

/// The keys that are not deleted.
pub(crate) async fn keys(state: &AppState) -> Result<Vec<KeyInfo>, ApiError> {
    let mut listed = Vec::new();
    for key in state.store.key_listing().await? {
        let uncounted = Uncounted::of(key.uncounted_since);
        listed.push(KeyInfo {
            id: key.id,
            label: key.label,
            providers: shown_providers(key.providers),
            enabled: key.enabled,
            limits: shown_limits(key.limits),
            project: key.project,
            uncounted,
            stopped_until: None,
            uncounted_since: key.uncounted_since,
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
    if let Some(label) = &edit.label {
        check_name("label", label)?;
    }
    let change = KeyChange {
        label: edit.label,
        project: edit.project,
        providers: providers_change(&state.config, edit.providers, edit.all_providers)?,
        expires: None,
    };
    if change.label.is_none() && change.project.is_none() && change.providers.is_none() {
        return Err(ApiError::invalid(NOTHING_TO_CHANGE));
    }
    let store = state.store.clone();
    finished(async move {
        store.edit_key(id, change).await?;
        tracing::info!(key_id = id, by, "key changed");
        Ok(())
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
    // The old key is dead once this is made, whether or not the new one
    // reaches anyone: the line must be there.
    finished(async move {
        let key = store.replace_key(id).await?;
        tracing::info!(key_id = id, by, "key replaced");
        Ok(CreatedKey {
            id,
            key,
            warnings: Vec::new(),
        })
    })
    .await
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
) -> Result<Json<Done>, ApiError> {
    set_key_enabled(&state, id(path, NO_SUCH_KEY)?, true, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(super) async fn disable(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Done>, ApiError> {
    set_key_enabled(&state, id(path, NO_SUCH_KEY)?, false, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(crate) async fn set_key_enabled(
    state: &AppState,
    id: i64,
    enabled: bool,
    by: &'static str,
) -> Result<(), ApiError> {
    let store = state.store.clone();
    finished(async move {
        if !store.set_key_enabled(id, enabled).await? {
            return Err(StoreError::NoSuchKey.into());
        }
        if enabled {
            tracing::info!(key_id = id, by, "key enabled");
        } else {
            tracing::info!(key_id = id, by, "key disabled");
        }
        Ok(())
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
