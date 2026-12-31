//! The routes that give a key or a project a cap of its own on requests under
//! way, in place of the config's.

use axum::extract::{Path, State};
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::{ApiError, BY_CLI, Done, Input, finished, id};
use crate::AppState;
use crate::config::MAX_PARALLEL;
use crate::store::StoreError;

const NO_SUCH_KEY: &str = "no such key";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewParallel {
    /// `None` goes back to the config's.
    pub parallel: Option<u32>,
}

impl NewParallel {
    fn checked(self) -> Result<Option<u32>, ApiError> {
        match self.parallel {
            Some(cap) if !(1..=MAX_PARALLEL).contains(&cap) => Err(ApiError::invalid(format!(
                "`parallel` must be 1 to {MAX_PARALLEL}"
            ))),
            cap => Ok(cap),
        }
    }
}

pub(super) async fn set_key(
    State(state): State<AppState>,
    path: Path<String>,
    Input(new): Input<NewParallel>,
) -> Result<Json<Done>, ApiError> {
    let id = id(path, NO_SUCH_KEY)?;
    let cap = new.checked()?;
    finished(async move {
        if !state.store.set_key_parallel(id, cap).await? {
            return Err(StoreError::NoSuchKey.into());
        }
        tracing::info!(key_id = id, cap, by = BY_CLI, "key parallel set");
        Ok(Json(Done {}))
    })
    .await
}

pub(super) async fn set_project(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Input(new): Input<NewParallel>,
) -> Result<Json<Done>, ApiError> {
    let cap = new.checked()?;
    finished(async move {
        let id = state.store.set_project_parallel(&name, cap).await?;
        tracing::info!(project_id = id, cap, by = BY_CLI, "project parallel set");
        Ok(Json(Done {}))
    })
    .await
}
