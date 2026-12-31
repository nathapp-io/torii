//! The operator's API. It is served only on the admin Unix socket, never on the
//! address callers use. The types here are also what the CLI reads and writes.

mod accounts;
pub mod client;
mod keys;
mod logins;
mod projects;
mod reload;
mod report;
mod rules;
pub mod socket;
mod ui;
mod uncounted;

use std::time::SystemTime;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{delete, get, patch, post, put};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Gateway;
use crate::store::{AccountKind, StoreError, UNAVAILABLE_MESSAGE, log_unavailable};
pub(crate) use accounts::{
    NO_SECRET, accounts, delete_account, disable_account, enable_account, order_accounts,
};
pub(crate) use keys::{
    create_key, delete_key, edit_key, keys, last_used, replace_key, set_key_enabled, set_key_limits,
};
pub use logins::{
    BrowserBack, NewBrowserLogin, NewLogin, PolledLogin, StartedBrowserLogin, StartedLogin,
};
pub use projects::{CreatedProject, NewProject, ProjectEdit, ProjectInfo};
pub(crate) use projects::{
    create_project, delete_project, edit_project, projects, set_project_enabled, set_project_limits,
};
pub(crate) use report::{GroupHistory, History, usage_history, used_today};
pub use ui::UiCode;
pub(crate) use uncounted::stopped;
pub use uncounted::{NewUncounted, Uncounted};

const NAME_MAX_CHARS: usize = 64;
/// Who asks for the changes made through this API, for the log.
const BY_CLI: &str = "cli";
/// Who asks for the changes made through the web UI's forms.
pub(crate) const BY_UI: &str = "ui";
pub(crate) const PROJECT_NAME_RULE: &str =
    "`name` must be 1 to 64 characters of a-z 0-9 . _ -, the first a letter or digit";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewKey {
    pub label: String,
    /// Absent allows every provider.
    #[serde(default)]
    pub providers: Option<Vec<String>>,
    #[serde(default)]
    pub limits: Vec<String>,
    /// The `default` project when absent.
    #[serde(default)]
    pub project: Option<String>,
    /// `30d` or `2027-03-01`; for ever when absent. Left out then, as a
    /// gateway from before it refuses a field it does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
}

/// What is absent stays.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyEdit {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub providers: Option<Vec<String>>,
    /// Lifts the restriction to `providers`.
    #[serde(default)]
    pub all_providers: bool,
    /// As in `NewKey`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    /// Lets the key work for ever.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_expiry: bool,
}

#[derive(Serialize, Deserialize)]
pub struct KeyInfo {
    pub id: i64,
    pub label: String,
    pub providers: Option<Vec<String>>,
    pub enabled: bool,
    pub limits: Vec<String>,
    pub project: String,
    /// `allow` or `refuse`; `allow` when an older gateway sends none.
    #[serde(default)]
    pub uncounted: Uncounted,
    /// The end of the window that stops the key now, in RFC 3339.
    pub stopped_until: Option<String>,
    /// These in RFC 3339. `None` when not known, also from an older gateway.
    #[serde(default)]
    pub created_at: Option<String>,
    /// `None` too for a key that works for ever.
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub expired: bool,
    /// When its last forwarded request came; `None` too when there was none.
    #[serde(default)]
    pub last_used: Option<String>,
    /// As stored, for the gateway's own use; not sent.
    #[serde(skip)]
    pub uncounted_since: Option<SystemTime>,
    #[serde(skip)]
    pub created: Option<SystemTime>,
    #[serde(skip)]
    pub expires: Option<SystemTime>,
}

/// The only kind of reply that carries a key. Deliberately not `Debug`.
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

/// Deliberately not `Debug`: it holds a secret.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSecret {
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
    /// As stored, whatever `state` says. For the web UI, not sent to the CLI.
    #[serde(skip)]
    pub enabled: bool,
    /// For the web UI only, not sent to the CLI: a ChatGPT account is named
    /// by provider and name rather than by id.
    #[serde(skip)]
    pub kind: AccountKind,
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

#[derive(Default, Serialize, Deserialize)]
pub struct UsageRow {
    pub group: String,
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    pub unknown_usage: u64,
    /// Requests with at least one of the four token counts.
    #[serde(default)]
    pub counted: u64,
    /// Those of them with no cost.
    #[serde(default)]
    pub unpriced: u64,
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

    pub(crate) fn status(&self) -> StatusCode {
        self.status
    }

    pub(crate) fn message(&self) -> &str {
        &self.message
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
            | StoreError::DuplicateProject
            | StoreError::ProjectInUse
            | StoreError::DefaultProject
            | StoreError::MasterKeyUnknown
            | StoreError::MasterKeyChanged
            | StoreError::ChatGptAccount
            | StoreError::NoSecret(_) => StatusCode::CONFLICT,
            StoreError::ReportTimedOut => {
                tracing::warn!(%error, "a report ran out of time");
                StatusCode::GATEWAY_TIMEOUT
            }
            StoreError::AccountOrder
            | StoreError::InvalidLimits
            | StoreError::ProviderNotInProject(_) => StatusCode::BAD_REQUEST,
            StoreError::NoSuchAccount | StoreError::NoSuchKey | StoreError::NoSuchProject => {
                StatusCode::NOT_FOUND
            }
            StoreError::ReportsBusy => StatusCode::SERVICE_UNAVAILABLE,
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
pub(crate) fn check_name(field: &str, value: &str) -> Result<(), ApiError> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c);
    if (1..=NAME_MAX_CHARS).contains(&value.len()) && value.chars().all(allowed) {
        return Ok(());
    }
    let message = format!("`{field}` must be 1 to {NAME_MAX_CHARS} characters of a-z 0-9 . _ -");
    Err(ApiError::invalid(message))
}

/// Runs a change in a task of its own, so that a caller who leaves does not
/// leave it half done, or done and not logged.
async fn finished<T: Send + 'static>(
    change: impl Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::spawn(change).await.unwrap_or_else(|error| {
        let error = match error.is_panic() {
            true => StoreError::Panicked,
            false => StoreError::Cancelled,
        };
        Err(error.into())
    })
}

/// A project's name: the rule of the others, and a letter or digit first, so
/// that it can go into a path.
pub(crate) fn is_project_name(name: &str) -> bool {
    check_name("name", name).is_ok() && name.starts_with(|c: char| c.is_ascii_alphanumeric())
}

pub(crate) fn check_project_name(name: &str) -> Result<(), ApiError> {
    is_project_name(name)
        .then_some(())
        .ok_or_else(|| ApiError::invalid(PROJECT_NAME_RULE))
}

#[cfg(test)]
mod tests;

pub fn build_admin_app(gateway: Gateway) -> Router {
    Router::new()
        .route("/keys", get(keys::list).post(keys::create))
        .route("/keys/{id}", patch(keys::edit).delete(keys::delete))
        .route("/keys/{id}/replace", post(keys::replace))
        .route("/keys/{id}/enable", post(keys::enable))
        .route("/keys/{id}/disable", post(keys::disable))
        .route("/keys/{id}/limits", put(keys::set_limits))
        .route("/keys/{id}/uncounted", put(uncounted::set_key))
        .route("/projects", get(projects::list).post(projects::create))
        .route(
            "/projects/{name}",
            patch(projects::edit).delete(projects::delete),
        )
        .route("/projects/{name}/limits", put(projects::set_limits))
        .route("/projects/{name}/uncounted", put(uncounted::set_project))
        .route("/projects/{name}/enable", post(projects::enable))
        .route("/projects/{name}/disable", post(projects::disable))
        .route("/accounts", get(accounts::list).post(accounts::add))
        .route("/accounts/{id}", delete(accounts::delete))
        .route("/accounts/{id}/secret", put(accounts::replace))
        .route("/accounts/{id}/enable", post(accounts::enable))
        .route("/accounts/{id}/disable", post(accounts::disable))
        .route("/logins", post(logins::start))
        .route("/logins/{id}/poll", post(logins::poll))
        .route("/logins/browser", post(logins::start_browser))
        .route("/logins/{id}/finish", post(logins::finish_browser))
        .route("/providers/{id}/order", put(accounts::order))
        .route("/status", get(report::status))
        .route("/usage", get(report::usage))
        .route("/reload", post(reload::reload))
        .route("/ui/code", post(ui::code))
        .fallback(|| async { ApiError::not_found("no such route") })
        .method_not_allowed_fallback(|| async {
            ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "that method is not allowed")
        })
        .with_state(gateway)
}
