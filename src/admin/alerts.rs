//! Trying out the command that alerts are told through.

use axum::extract::State;
use axum::response::Json;

use super::{ApiError, BY_CLI, Done};
use crate::AppState;
use crate::alerts;

const NOT_SET: &str = "there is no command for alerts: set `command` under [alerts] in the config \
                       and run `torii reload`";

pub(super) async fn test(State(state): State<AppState>) -> Result<Json<Done>, ApiError> {
    let ran = alerts::test(&state).await;
    let ran = ran.ok_or_else(|| ApiError::conflict(NOT_SET))?;
    tracing::info!(by = BY_CLI, worked = ran.is_ok(), "alerts tested");
    ran.map_err(|fault| ApiError::conflict(&fault.to_string()))?;
    Ok(Json(Done {}))
}
