//! The web UI, served on a port of its own.

mod guard;
mod numbers;
mod pages;
mod port;
mod sessions;
mod signed_in;

use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::{FormRejection, QueryRejection};
use axum::extract::{FromRef, FromRequestParts, Query, Request, State};
use axum::http::header::{CONTENT_TYPE, LOCATION, SET_COOKIE};
use axum::http::{HeaderName, StatusCode};
use axum::response::{AppendHeaders, IntoResponse, Response};
use axum::routing::{any, get, post};
use serde::Deserialize;

pub(crate) use guard::loopback_host;
pub(crate) use port::Closing;
pub use port::{UiPort, UiState};

use crate::Gateway;
use sessions::Sessions;
use signed_in::{COOKIE_NAME, Form, SignedIn};

/// Small conveniences; the pages work without it.
const SCRIPT: &str = include_str!("assets/app.js");
const ICON: &str = include_str!("assets/icon.svg");
const STYLES: &str = concat!(
    include_str!("assets/app.css"),
    include_str!("assets/content.css"),
    include_str!("assets/forms.css")
);

#[derive(Clone)]
struct App {
    gateway: Gateway,
    /// Of this opening of the port.
    sessions: Arc<Sessions>,
    /// Of this opening too.
    numbers: Arc<numbers::Cache>,
    /// Those of the month, when only the totals want them.
    month: Arc<numbers::Cache>,
}

impl FromRef<App> for Arc<Sessions> {
    fn from_ref(app: &App) -> Arc<Sessions> {
        app.sessions.clone()
    }
}

/// What one opening of the port serves. It holds the gateway for the pages to
/// read from.
fn app(gateway: Gateway, sessions: Arc<Sessions>) -> Router {
    let pages = Router::new()
        .route("/login", get(login_page).post(login))
        .route("/assets/app.css", get(styles))
        .route("/assets/app.js", get(script))
        .route("/assets/icon.svg", get(icon))
        .route("/s/{path}/", get(pages::projects::all))
        .route("/s/{path}/projects/{name}", get(pages::project::one))
        .route("/s/{path}/accounts", get(pages::accounts::list))
        .route("/s/{path}/usage", get(pages::usage::totals))
        .route("/s/{path}/requests", get(pages::requests::latest))
        .route("/s/{path}/health", get(pages::health::accounts))
        .route("/s/{path}/sign-out", post(sign_out))
        .route("/s/{path}/{*rest}", any(missing))
        .merge(pages::forms::routes())
        .fallback(|| async { pages::no_session() })
        .method_not_allowed_fallback(wrong_method)
        .with_state(App {
            gateway,
            sessions,
            numbers: Arc::default(),
            month: Arc::default(),
        });
    guard::around(pages)
}

/// The code in the sign-in link. Deliberately not `Debug`, nor is the form's.
#[derive(Deserialize)]
struct Link {
    #[serde(default)]
    code: String,
}

/// The form behind the link's button.
#[derive(Deserialize)]
struct Code {
    code: String,
}

/// Shows the button and leaves the code alone, so that a preview of the link
/// does not use it, or learn whether it is good.
async fn login_page(query: Result<Query<Link>, QueryRejection>) -> Response {
    match query {
        Ok(Query(Link { code })) => pages::sign_in(&code).into_response(),
        Err(_) => pages::refused(StatusCode::BAD_REQUEST).into_response(),
    }
}

/// The code is this form's token: there is no session yet to give one.
async fn login(
    State(sessions): State<Arc<Sessions>>,
    form: Result<axum::Form<Code>, FormRejection>,
) -> Response {
    let Ok(axum::Form(Code { code })) = form else {
        return pages::refused(StatusCode::BAD_REQUEST).into_response();
    };
    let Some(new) = sessions.sign_in(&code) else {
        return pages::used_link().into_response();
    };
    tracing::info!("signed in to the web UI");
    let base = format!("/s/{}/", new.path);
    // The path keeps the cookie from every other app on this host.
    let cookie = cookie(&new.secret, &base, "");
    let headers: [(HeaderName, String); 2] = [(LOCATION, base), (SET_COOKIE, cookie)];
    (StatusCode::SEE_OTHER, AppendHeaders(headers)).into_response()
}

fn cookie(value: &str, path: &str, more: &str) -> String {
    format!("{COOKIE_NAME}={value}; Path={path}{more}; HttpOnly; SameSite=Strict")
}

async fn styles() -> impl IntoResponse {
    ([(CONTENT_TYPE, "text/css; charset=utf-8")], STYLES)
}

async fn script() -> impl IntoResponse {
    ([(CONTENT_TYPE, "text/javascript; charset=utf-8")], SCRIPT)
}

/// Named by every page, so that a browser asks for no other.
async fn icon() -> impl IntoResponse {
    ([(CONTENT_TYPE, "image/svg+xml")], ICON)
}

/// The fields of a form that has only its token.
#[derive(Deserialize)]
struct Nothing {}

async fn sign_out(signed: SignedIn, Form(Nothing {}): Form<Nothing>) -> Response {
    signed.sessions.sign_out(&signed.session);
    tracing::info!("signed out of the web UI");
    let cleared = cookie("", &format!("{}/", signed.base), "; Max-Age=0");
    let headers = AppendHeaders([(SET_COOKIE, cleared)]);
    (headers, pages::signed_out()).into_response()
}

/// A page that is not there, said only to who is signed in.
async fn missing(signed: SignedIn) -> impl IntoResponse {
    pages::missing(&signed.base)
}

/// Under `/s/` even this is said only to who is signed in.
async fn wrong_method(State(app): State<App>, request: Request) -> Response {
    let (mut parts, _) = request.into_parts();
    if parts.uri.path().starts_with("/s/")
        && let Err(refused) = SignedIn::from_request_parts(&mut parts, &app.sessions).await
    {
        return refused;
    }
    pages::refused(StatusCode::METHOD_NOT_ALLOWED).into_response()
}

#[cfg(test)]
mod tests;
