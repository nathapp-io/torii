//! What a handler asks for so that only a signed-in browser reaches it.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{FromRef, FromRequest, FromRequestParts, Request};
use axum::http::header::{CONTENT_TYPE, COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;

use super::pages;
use super::sessions::{Session, Sessions};

pub(super) const COOKIE_NAME: &str = "torii";

/// The session of the request, and where its pages live. Without one, the
/// answer is the same whatever was wrong. Deliberately not `Debug`.
pub(super) struct SignedIn {
    pub session: Session,
    /// `/s/<path>`
    pub base: String,
    pub sessions: Arc<Sessions>,
}

impl<S> FromRequestParts<S> for SignedIn
where
    Arc<Sessions>: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<SignedIn, Response> {
        let sessions = Arc::<Sessions>::from_ref(state);
        let path = parts.uri.path().strip_prefix("/s/");
        let path = path.and_then(|rest| rest.split_once('/'));
        let found = path.and_then(|(path, _)| {
            let session = sessions.find(path, &cookies(&parts.headers))?;
            Some((session, format!("/s/{path}")))
        });
        let Some((session, base)) = found else {
            return Err(pages::no_session().into_response());
        };
        Ok(SignedIn {
            session,
            base,
            sessions,
        })
    }
}

/// Every value of the cookie's name. A browser sends a host's cookies to each
/// of its ports, so another local app can add one of the same name, or one of
/// bytes that are not text.
fn cookies(headers: &HeaderMap) -> Vec<&str> {
    let pairs = headers.get_all(COOKIE).iter();
    let pairs = pairs.flat_map(|value| value.as_bytes().split(|byte| *byte == b';'));
    let values = pairs.filter_map(|pair| {
        let value = pair.trim_ascii().strip_prefix(COOKIE_NAME.as_bytes())?;
        std::str::from_utf8(value.strip_prefix(b"=")?).ok()
    });
    values.collect()
}

/// A form of a signed-in page. Its token is used up before anything else is
/// looked at, so that a form sent twice does nothing the second time.
pub(super) struct Form<T>(pub T);

impl<S, T> FromRequest<S> for Form<T>
where
    Arc<Sessions>: FromRef<S>,
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Form<T>, Response> {
        let (mut parts, body) = request.into_parts();
        let signed = SignedIn::from_request_parts(&mut parts, state).await?;
        // Before the body is looked at, so that the token stays good.
        if !is_form(&parts.headers) {
            return Err(unreadable());
        }
        let request = Request::from_parts(parts.clone(), body);
        let body = Bytes::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let fields = url::form_urlencoded::parse(&body);
        let mut tokens = fields.filter(|(name, _)| name == "token");
        let token = tokens.next();
        if tokens.next().is_some() {
            return Err(unreadable());
        }
        if !token.is_some_and(|(_, token)| signed.sessions.use_token(&signed.session, &token)) {
            return Err(pages::refused(StatusCode::CONFLICT).into_response());
        }
        let request = Request::from_parts(parts, Body::from(body));
        axum::Form::<T>::from_request(request, state)
            .await
            .map(|axum::Form(fields)| Form(fields))
            // The framework's own words would quote what was sent.
            .map_err(|_| unreadable())
    }
}

fn is_form(headers: &HeaderMap) -> bool {
    let kind = headers
        .get(CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok());
    kind.and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim() == "application/x-www-form-urlencoded")
}

fn unreadable() -> Response {
    pages::refused(StatusCode::BAD_REQUEST).into_response()
}
