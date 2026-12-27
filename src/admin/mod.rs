//! The operator's API. It is served only on the admin Unix socket, never on the
//! address callers use. The types here are also what the CLI reads and writes.

mod accounts;
pub mod client;
mod keys;
mod report;
pub mod socket;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post, put};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::store::{StoreError, UNAVAILABLE_MESSAGE, log_unavailable};

const NAME_MAX_CHARS: usize = 64;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewKey {
    pub label: String,
    /// Absent allows every provider.
    #[serde(default)]
    pub providers: Option<Vec<String>>,
    #[serde(default)]
    pub limits: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct KeyInfo {
    pub id: i64,
    pub label: String,
    pub providers: Option<Vec<String>>,
    pub enabled: bool,
    pub limits: Vec<String>,
}

/// The only reply that carries a key. Deliberately not `Debug`.
#[derive(Serialize, Deserialize)]
pub struct CreatedKey {
    pub id: i64,
    pub key: String,
    pub warnings: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewLimits {
    pub limits: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Warnings {
    pub warnings: Vec<String>,
}

/// Deliberately not `Debug`: it holds a secret.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAccount {
    pub provider: String,
    pub name: String,
    pub secret: String,
}

#[derive(Serialize, Deserialize)]
pub struct AccountInfo {
    pub id: i64,
    pub provider: String,
    pub name: String,
    /// `active`, `cooling`, `disabled` or `unreadable`.
    pub state: String,
    pub until: Option<String>,
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct StatusRow {
    #[serde(flatten)]
    pub account: AccountInfo,
    /// Since midnight UTC.
    pub requests: u64,
    pub tokens: u64,
    /// Live sessions bound to the account.
    pub sessions: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewOrder {
    pub names: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct UsageRow {
    pub group: String,
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    pub unknown_usage: u64,
}

/// The body of every reply that is not a success.
#[derive(Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

/// The reply to a change that has nothing to say.
#[derive(Serialize, Deserialize)]
pub struct Done {}

pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> ApiError {
        ApiError {
            status,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::BAD_REQUEST, message)
    }

    fn not_found(message: &str) -> ApiError {
        ApiError::new(StatusCode::NOT_FOUND, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            error: self.message,
        };
        (self.status, Json(body)).into_response()
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> ApiError {
        let status = match error {
            StoreError::DuplicateLabel
            | StoreError::DuplicateAccount
            | StoreError::MasterKeyUnknown => StatusCode::CONFLICT,
            StoreError::ReportTimedOut => {
                tracing::warn!(%error, "a report ran out of time");
                StatusCode::GATEWAY_TIMEOUT
            }
            StoreError::AccountOrder | StoreError::InvalidLimits => StatusCode::BAD_REQUEST,
            StoreError::NoSuchAccount => StatusCode::NOT_FOUND,
            _ if error.is_unavailable() => {
                log_unavailable(&error);
                return ApiError::new(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE_MESSAGE);
            }
            _ => {
                tracing::error!(%error, "store failed");
                let message = "the gateway store failed";
                return ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message);
            }
        };
        ApiError::new(status, error.to_string())
    }
}

/// A JSON request body. The parser's message is dropped, because it quotes what
/// it found, which may be a secret.
struct Input<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Input<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let refused = || ApiError::invalid("the request body is not valid for this route");
        let body = Bytes::from_request(request, state)
            .await
            .map_err(|_| refused())?;
        serde_json::from_slice(&body)
            .map(Input)
            .map_err(|_| refused())
    }
}

/// The id in a path. One that is not a number names nothing.
fn id(path: Path<String>, missing: &str) -> Result<i64, ApiError> {
    path.0.parse().map_err(|_| ApiError::not_found(missing))
}

/// A key label or account name: 1 to 64 of `a-z`, `0-9`, `.`, `_` and `-`.
fn check_name(field: &str, value: &str) -> Result<(), ApiError> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c);
    if (1..=NAME_MAX_CHARS).contains(&value.len()) && value.chars().all(allowed) {
        return Ok(());
    }
    let message = format!("`{field}` must be 1 to {NAME_MAX_CHARS} characters of a-z 0-9 . _ -");
    Err(ApiError::invalid(message))
}

#[cfg(test)]
mod tests;

pub fn build_admin_app(state: AppState) -> Router {
    Router::new()
        .route("/keys", get(keys::list).post(keys::create))
        .route("/keys/{id}/enable", post(keys::enable))
        .route("/keys/{id}/disable", post(keys::disable))
        .route("/keys/{id}/limits", put(keys::set_limits))
        .route("/accounts", get(accounts::list).post(accounts::add))
        .route("/accounts/{id}/enable", post(accounts::enable))
        .route("/accounts/{id}/disable", post(accounts::disable))
        .route("/providers/{id}/order", put(accounts::order))
        .route("/status", get(report::status))
        .route("/usage", get(report::usage))
        .fallback(|| async { ApiError::not_found("no such route") })
        .method_not_allowed_fallback(|| async {
            ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "that method is not allowed")
        })
        .with_state(state)
}
