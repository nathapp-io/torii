//! Taking a changed config file.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Json;

use super::{ApiError, BY_CLI, finished};
use crate::live::{Changes, Live, ReloadError};

pub(super) async fn reload(State(live): State<Arc<Live>>) -> Result<Json<Changes>, ApiError> {
    reload_config(live, BY_CLI).await.map(Json)
}

/// Logs the outcome, whichever it is.
async fn reload_config(live: Arc<Live>, by: &'static str) -> Result<Changes, ApiError> {
    finished(async move {
        match live.reload().await {
            Ok(changes) => {
                tracing::info!(
                    added = changes.added.len(),
                    changed = changes.changed.len(),
                    removed = changes.removed.len(),
                    by,
                    "config reloaded"
                );
                Ok(changes)
            }
            Err(error) => {
                tracing::warn!(%error, by, "config not reloaded");
                let status = match error {
                    ReloadError::Config(_) => StatusCode::BAD_REQUEST,
                    ReloadError::Listen => StatusCode::CONFLICT,
                };
                Err(ApiError::new(status, error.to_string()))
            }
        }
    })
    .await
}
