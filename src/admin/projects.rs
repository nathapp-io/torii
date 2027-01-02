//! Projects. As for keys, the handlers call functions that hold the rules and
//! are told who asks.

use std::time::SystemTime;

use axum::extract::{Path, State};
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::rules::{
    NOTHING_TO_CHANGE, configured, limit_rules, providers_change, shown_limits, shown_providers,
    warnings,
};
use super::{
    ApiError, BY_CLI, Done, Input, NewLimits, Uncounted, Warnings, check_project_name, finished,
    stopped,
};
use crate::AppState;
use crate::store::{Scope, StoreError};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProject {
    pub name: String,
    /// Absent allows every provider.
    #[serde(default)]
    pub providers: Option<Vec<String>>,
    #[serde(default)]
    pub limits: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct CreatedProject {
    pub id: i64,
    pub warnings: Vec<String>,
}

/// What is absent stays.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectEdit {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub providers: Option<Vec<String>>,
    /// Lifts the restriction to `providers`.
    #[serde(default)]
    pub all_providers: bool,
}

#[derive(Serialize, Deserialize)]
pub struct ProjectInfo {
    #[serde(skip)]
    pub(crate) snapshot: Option<crate::store::ProjectSnapshot>,
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    /// Those not deleted.
    pub keys: u64,
    pub providers: Option<Vec<String>>,
    pub limits: Vec<String>,
    /// As `KeyInfo::uncounted`.
    #[serde(default)]
    pub uncounted: Uncounted,
    /// As `KeyInfo::stopped_until`.
    pub stopped_until: Option<String>,
    /// As `KeyInfo::parallel`.
    #[serde(default)]
    pub parallel: Option<u32>,
    /// As `KeyInfo::uncounted_since`.
    #[serde(skip)]
    pub uncounted_since: Option<SystemTime>,
}

pub(super) async fn list(
    State(state): State<AppState>,
) -> Result<Json<Vec<ProjectInfo>>, ApiError> {
    let mut listed = projects(&state).await?;
    // Only this listing reads the ledger for what is stopped now.
    let stopped = stopped(&state, &[], &listed).await?;
    for project in &mut listed {
        project.stopped_until = stopped
            .get(&Scope::Project(project.id))
            .map(|stop| stop.until.clone());
    }
    Ok(Json(listed))
}

/// The projects that are not deleted.
pub(crate) async fn projects(state: &AppState) -> Result<Vec<ProjectInfo>, ApiError> {
    let projects = state.store.project_listing().await?.into_iter();
    let listed = projects.map(|project| {
        let uncounted = Uncounted::of(project.uncounted_since);
        ProjectInfo {
            snapshot: project.snapshot,
            id: project.id,
            name: project.name,
            enabled: project.enabled,
            keys: project.keys,
            providers: shown_providers(project.providers),
            limits: shown_limits(project.limits),
            uncounted,
            stopped_until: None,
            parallel: project.parallel,
            uncounted_since: project.uncounted_since,
        }
    });
    Ok(listed.collect())
}

pub(super) async fn create(
    State(state): State<AppState>,
    Input(new): Input<NewProject>,
) -> Result<Json<CreatedProject>, ApiError> {
    create_project(&state, new, BY_CLI).await.map(Json)
}

pub(crate) async fn create_project(
    state: &AppState,
    new: NewProject,
    by: &'static str,
) -> Result<CreatedProject, ApiError> {
    check_project_name(&new.name)?;
    configured(&state.config, new.providers.as_deref())?;
    let rules = limit_rules(&new.limits)?;
    let state = state.clone();
    finished(async move {
        let providers = new.providers.as_deref();
        let project = state
            .store
            .create_project(&new.name, providers, &rules)
            .await?;
        tracing::info!(project_id = project.id, by, "project created");
        Ok(CreatedProject {
            id: project.id,
            warnings: warnings(&state, providers, &rules).await,
        })
    })
    .await
}

pub(super) async fn edit(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Input(edit): Input<ProjectEdit>,
) -> Result<Json<Done>, ApiError> {
    edit_project(&state, &name, edit, BY_CLI).await?;
    Ok(Json(Done {}))
}

/// Save the web form in one conditional write. None means a stale form.
pub(crate) async fn save_project(
    state: &AppState,
    project: &ProjectInfo,
    edit: Option<ProjectEdit>,
    limits: Option<Vec<String>>,
) -> Result<Option<Vec<String>>, ApiError> {
    let Some(old) = project.snapshot.clone() else {
        return Err(ApiError::conflict(
            "Cannot read the stored project settings",
        ));
    };
    let (name, providers) = if let Some(edit) = edit {
        if let Some(name) = &edit.name {
            check_project_name(name)?;
        }
        (
            edit.name,
            providers_change(&state.config, edit.providers, edit.all_providers)?,
        )
    } else {
        (None, None)
    };
    let changed = name.is_some() || providers.is_some();
    let rules = limits.as_deref().map(limit_rules).transpose()?;
    let allowed = match &providers {
        Some(crate::store::Providers::Only(list)) => Some(list.clone()),
        Some(crate::store::Providers::All) => None,
        None => project.providers.clone(),
    };
    let state = state.clone();
    finished(async move {
        let id = old.id;
        if !state
            .store
            .save_project(old, name, providers, rules.as_deref())
            .await?
        {
            return Ok(None);
        }
        if changed {
            tracing::info!(project_id = id, by = super::BY_UI, "project changed");
        }
        if let Some(rules) = rules {
            tracing::info!(project_id = id, by = super::BY_UI, "project limits set");
            return Ok(Some(warnings(&state, allowed.as_deref(), &rules).await));
        }
        Ok(Some(Vec::new()))
    })
    .await
}

pub(crate) async fn edit_project(
    state: &AppState,
    name: &str,
    edit: ProjectEdit,
    by: &'static str,
) -> Result<(), ApiError> {
    if let Some(new_name) = &edit.name {
        check_project_name(new_name)?;
    }
    let providers = providers_change(&state.config, edit.providers, edit.all_providers)?;
    if edit.name.is_none() && providers.is_none() {
        return Err(ApiError::invalid(NOTHING_TO_CHANGE));
    }
    let (store, name) = (state.store.clone(), name.to_string());
    finished(async move {
        let new_name = edit.name.as_deref();
        let id = store.edit_project(&name, new_name, providers).await?;
        tracing::info!(project_id = id, by, "project changed");
        Ok(())
    })
    .await
}

pub(super) async fn set_limits(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Input(new): Input<NewLimits>,
) -> Result<Json<Warnings>, ApiError> {
    let warnings = set_project_limits(&state, &name, &new.limits, BY_CLI).await?;
    Ok(Json(Warnings { warnings }))
}

/// Returns the warnings about the new rules.
pub(crate) async fn set_project_limits(
    state: &AppState,
    name: &str,
    texts: &[String],
    by: &'static str,
) -> Result<Vec<String>, ApiError> {
    let rules = limit_rules(texts)?;
    let (state, name) = (state.clone(), name.to_string());
    finished(async move {
        let projects = state.store.project_listing().await?;
        let found = projects.into_iter().find(|project| project.name == name);
        let project = found.ok_or(StoreError::NoSuchProject)?;
        let id = state.store.set_project_limits(&name, &rules).await?;
        tracing::info!(project_id = id, by, "project limits set");
        // With a list that cannot be read, any provider may be meant.
        let allowed = project.providers.ok().flatten();
        Ok(warnings(&state, allowed.as_deref(), &rules).await)
    })
    .await
}

pub(super) async fn enable(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Done>, ApiError> {
    set_project_enabled(&state, &name, true, None, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(super) async fn disable(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Done>, ApiError> {
    set_project_enabled(&state, &name, false, None, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(crate) async fn set_project_enabled(
    state: &AppState,
    name: &str,
    enabled: bool,
    expected: Option<i64>,
    by: &'static str,
) -> Result<(), ApiError> {
    let (store, name) = (state.store.clone(), name.to_string());
    finished(async move {
        let id = store
            .set_project_enabled_if(&name, enabled, expected)
            .await?;
        if enabled {
            tracing::info!(project_id = id, by, "project enabled");
        } else {
            tracing::info!(project_id = id, by, "project disabled");
        }
        Ok(())
    })
    .await
}

pub(super) async fn delete(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Done>, ApiError> {
    delete_project(&state, &name, None, BY_CLI).await?;
    Ok(Json(Done {}))
}

pub(crate) async fn delete_project(
    state: &AppState,
    name: &str,
    expected: Option<i64>,
    by: &'static str,
) -> Result<(), ApiError> {
    let (store, name) = (state.store.clone(), name.to_string());
    finished(async move {
        let id = store.delete_project_if(&name, expected).await?;
        tracing::info!(project_id = id, by, "project deleted");
        Ok(())
    })
    .await
}
