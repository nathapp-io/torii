//! Which path of the operator's API does what.

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post, put};

use super::{
    ApiError, account_test, accounts, alerts, health, keys, logins, parallel, projects, refusals,
    reload, report, requests, ui, uncounted,
};
use crate::Gateway;

pub fn build_admin_app(gateway: Gateway) -> Router {
    Router::new()
        .route("/keys", get(keys::list).post(keys::create))
        .route("/keys/{id}", patch(keys::edit).delete(keys::delete))
        .route("/keys/{id}/replace", post(keys::replace))
        .route("/keys/{id}/enable", post(keys::enable))
        .route("/keys/{id}/disable", post(keys::disable))
        .route("/keys/{id}/limits", put(keys::set_limits))
        .route("/keys/{id}/uncounted", put(uncounted::set_key))
        .route("/keys/{id}/parallel", put(parallel::set_key))
        .route("/projects", get(projects::list).post(projects::create))
        .route(
            "/projects/{name}",
            patch(projects::edit).delete(projects::delete),
        )
        .route("/projects/{name}/limits", put(projects::set_limits))
        .route("/projects/{name}/uncounted", put(uncounted::set_project))
        .route("/projects/{name}/parallel", put(parallel::set_project))
        .route("/projects/{name}/enable", post(projects::enable))
        .route("/projects/{name}/disable", post(projects::disable))
        .route("/accounts", get(accounts::list).post(accounts::add))
        .route("/accounts/{id}", delete(accounts::delete))
        .route("/accounts/{id}/secret", put(accounts::replace))
        .route("/accounts/{id}/test", post(account_test::test))
        .route("/accounts/{id}/enable", post(accounts::enable))
        .route("/accounts/{id}/disable", post(accounts::disable))
        .route("/logins", post(logins::start))
        .route("/logins/{id}/poll", post(logins::poll))
        .route("/logins/browser", post(logins::start_browser))
        .route("/logins/{id}/finish", post(logins::finish_browser))
        .route("/providers/{id}/order", put(accounts::order))
        .route("/status", get(report::status))
        .route("/usage", get(report::usage))
        .route("/usage/kept", get(report::kept))
        .route("/refusals", get(refusals::list))
        .route("/health", get(health::list))
        .route("/requests", get(requests::list))
        .route("/alerts/test", post(alerts::test))
        .route("/reload", post(reload::reload))
        .route("/ui/code", post(ui::code))
        .fallback(|| async { ApiError::not_found("no such route") })
        .method_not_allowed_fallback(|| async {
            ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "that method is not allowed")
        })
        .with_state(gateway)
}
