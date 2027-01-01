//! A code that signs in to the web UI, given only over the admin socket and
//! only while torii itself holds the UI's port.

use std::net::SocketAddr;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::Gateway;
use crate::ui::UiState;

/// Deliberately not `Debug`: it holds a code.
#[derive(Serialize, Deserialize)]
pub struct UiCode {
    /// Where the UI is listening.
    pub address: SocketAddr,
    pub code: String,
}

pub(super) async fn code(State(gateway): State<Gateway>) -> Result<Json<UiCode>, ApiError> {
    let made = gateway.ui().new_code();
    let (address, code) = made.map_err(|state| {
        let message = match state {
            UiState::Failed { listen, reason } => format!(
                "the web UI could not listen on {listen}: {reason}; free the port or change \
                 `ui.listen`, then run `torii reload`"
            ),
            // An open port gives a code, so what is left is one that is off.
            UiState::Off | UiState::Open { .. } => "the web UI is off; set `enabled = true` \
                 under `[ui]` in the config file and run `torii reload`"
                .to_string(),
        };
        ApiError::new(StatusCode::CONFLICT, message)
    })?;
    Ok(Json(UiCode { address, code }))
}
