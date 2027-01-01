//! What every request passes before it reaches a route, and what every reply
//! carries.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::header::{ALLOW, HOST, ORIGIN};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use futures_util::FutureExt;

use super::pages;

const BODY_LIMIT: usize = 64 * 1024;
/// For a body to arrive, so that one which never does ends its connection.
const BODY_TIME: Duration = Duration::from_secs(10);

const HEADERS: [(&str, &str); 7] = [
    (
        "content-security-policy",
        "default-src 'none'; style-src 'self'; script-src 'self'; img-src 'self'; \
         form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
    ),
    // Keeps a session's path from other apps, and still sends a form's origin.
    ("referrer-policy", "same-origin"),
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "DENY"),
    ("cross-origin-resource-policy", "same-origin"),
    ("cross-origin-opener-policy", "same-origin"),
];

/// `pages` behind the guard. They are one service behind it, so that no route
/// of theirs, however it is added, is reached another way.
pub(super) fn around(pages: Router) -> Router {
    Router::new()
        .fallback_service(pages)
        .layer(middleware::from_fn(guard))
}

async fn guard(request: Request, next: Next) -> Response {
    let mut reply = answer(request, next).await;
    // Who is not signed in is not told which methods a route takes.
    if reply.status() == StatusCode::UNAUTHORIZED {
        reply.headers_mut().remove(ALLOW);
    }
    for (name, value) in HEADERS {
        let name = HeaderName::from_static(name);
        let value = HeaderValue::from_static(value);
        reply.headers_mut().insert(name, value);
    }
    reply
}

async fn answer(request: Request, next: Next) -> Response {
    // A request line with a host of its own could disagree with `Host`.
    let direct = request.uri().authority().is_none();
    let Some(host) = loopback_host(request.headers()).filter(|_| direct) else {
        return pages::refused(StatusCode::FORBIDDEN).into_response();
    };
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    if !reads && !is_own_origin(request.headers(), host) {
        return pages::refused(StatusCode::FORBIDDEN).into_response();
    }
    // Read whole here, so that the limit holds for every route, and so that
    // what is asked about a session is asked once the request is all there.
    let (parts, body) = request.into_parts();
    let body = match tokio::time::timeout(BODY_TIME, to_bytes(body, BODY_LIMIT)).await {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return pages::refused(StatusCode::PAYLOAD_TOO_LARGE).into_response(),
        Err(_) => return pages::refused(StatusCode::REQUEST_TIMEOUT).into_response(),
    };
    let request = Request::from_parts(parts, Body::from(body));
    // A page that panics still answers, with the headers.
    let served = AssertUnwindSafe(next.run(request)).catch_unwind().await;
    served.unwrap_or_else(|_| pages::refused(StatusCode::INTERNAL_SERVER_ERROR).into_response())
}

/// The one value of a header that must be there exactly once.
fn only(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    values.next().is_none().then(|| first.to_str().ok())?
}

/// The `Host`, if it names this machine. Any port is taken, for a tunnel. A
/// foreign name that resolves to this machine is not one that does.
pub(crate) fn loopback_host(headers: &HeaderMap) -> Option<&str> {
    only(headers, HOST).filter(|host| is_loopback(host))
}

fn is_loopback(host: &str) -> bool {
    let (loopback, after) = match host.strip_prefix('[') {
        Some(rest) => {
            let Some((address, after)) = rest.split_once(']') else {
                return false;
            };
            let address = address.parse::<Ipv6Addr>();
            (address.is_ok_and(|a| a.is_loopback()), after)
        }
        None => {
            let (name, after) = host.split_at(host.find(':').unwrap_or(host.len()));
            let address = name.parse::<Ipv4Addr>();
            let loopback = address.is_ok_and(|a| a.is_loopback());
            (loopback || name.eq_ignore_ascii_case("localhost"), after)
        }
    };
    loopback && (after.is_empty() || after.strip_prefix(':').is_some_and(is_port))
}

fn is_port(port: &str) -> bool {
    // `parse` alone would take a sign.
    port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

/// Whether the request was sent by a page of this same address.
fn is_own_origin(headers: &HeaderMap, host: &str) -> bool {
    let own = format!("http://{host}");
    only(headers, ORIGIN).is_some_and(|origin| origin.eq_ignore_ascii_case(&own))
}

#[cfg(test)]
mod tests;
