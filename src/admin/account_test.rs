//! Trying out an account's secret when the operator asks for it.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::accounts::{NO_SUCH_ACCOUNT, UNKNOWN_PROVIDER};
use super::probe::{Probed, probe};
use super::{ApiError, BY_CLI, id};
use crate::AppState;
use crate::config::AuthStyle;
use crate::pool::Outcome;
use crate::store::log_unrecorded;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Works,
    Refused,
    OutOfQuota,
    Unexpected,
    NotReached,
}

impl Verdict {
    pub(crate) fn of(status: StatusCode) -> Verdict {
        match status.as_u16() {
            200..=299 => Verdict::Works,
            401 | 403 => Verdict::Refused,
            402 | 429 => Verdict::OutOfQuota,
            _ => Verdict::Unexpected,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Tested {
    /// `None` when there was no reply.
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub verdict: Verdict,
    /// The header that the secret was sent in.
    pub sent_in: String,
    /// Whether torii chose that header, as `auth` leaves it to the caller.
    pub mirrored: bool,
}

/// Also of a disabled account, which stays so. Only a good answer changes
/// anything: it ends the account's rest, as one to a caller does.
pub(super) async fn test(
    State(state): State<AppState>,
    path: Path<String>,
) -> Result<Json<Tested>, ApiError> {
    let id = id(path, NO_SUCH_ACCOUNT)?;
    let accounts = state.store.list_accounts(None).await?;
    let account = accounts.into_iter().find(|account| account.id == id);
    let account = account.ok_or_else(|| ApiError::not_found(NO_SUCH_ACCOUNT))?;
    let Some(provider) = state.config.providers.get(&account.provider) else {
        return Err(ApiError::not_found(UNKNOWN_PROVIDER));
    };
    let Probed {
        status,
        latency,
        sent_in,
        taken,
        ..
    } = probe(&state, provider, &account, None).await?;
    let verdict = status.map_or(Verdict::NotReached, Verdict::of);
    if verdict == Verdict::Works
        && !state.superseded(provider)
        && let Err(error) = state.pool.report(taken, &Outcome::Ok)
    {
        log_unrecorded(&provider.id, &error);
    }
    let status = status.map(|status| status.as_u16());
    tracing::info!(account_id = id, by = BY_CLI, status, "account tested");
    Ok(Json(Tested {
        status,
        latency_ms: u64::try_from(latency.as_millis()).unwrap_or(u64::MAX),
        verdict,
        sent_in,
        mirrored: provider.auth == AuthStyle::Mirror,
    }))
}
