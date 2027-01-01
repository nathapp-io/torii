//! Taking a changed config file.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Json;

use super::{ApiError, BY_CLI, finished};
use crate::Gateway;
use crate::live::{Changes, ReloadError, UiChange};

pub(super) async fn reload(State(gateway): State<Gateway>) -> Result<Json<Changes>, ApiError> {
    reload_config(gateway, BY_CLI).await.map(Json)
}

/// Logs the outcome, whichever it is.
async fn reload_config(gateway: Gateway, by: &'static str) -> Result<Changes, ApiError> {
    finished(async move {
        match gateway.reload().await {
            Ok(changes) => {
                tracing::info!(
                    added = changes.added.len(),
                    changed = changes.changed.len(),
                    removed = changes.removed.len(),
                    // Left out when the UI's port stayed as it was.
                    ui = changes.ui.map(UiChange::word),
                    by,
                    "config reloaded"
                );
                Ok(changes)
            }
            Err(error) => {
                tracing::warn!(%error, by, "config not reloaded");
                let status = match error {
                    ReloadError::Config(_) => StatusCode::BAD_REQUEST,
                    ReloadError::Listen(_) | ReloadError::Ui { .. } => StatusCode::CONFLICT,
                };
                Err(ApiError::new(status, error.to_string()))
            }
        }
    })
    .await
}
