//! Holding a request to the limits of its key and of its key's project.

use std::time::SystemTime;

use axum::http::header::{self, HeaderValue};
use axum::response::Response;

use super::Refusal;
use crate::AppState;
use crate::limits::{self, LimitRule, Reached, Rules};
use crate::store::{FoundProject, Scope, StoreError};
use crate::wire::{GatewayErrorKind, Wire, gateway_error};

/// The refusal of a key that has reached one of its limits, or one of those
/// its project's keys share. Nothing is recorded for it, so it does not count
/// against them.
pub(super) async fn over_limit(
    state: &AppState,
    key_id: i64,
    limits: Result<Vec<LimitRule>, StoreError>,
    project: FoundProject,
    wire: Wire,
) -> Result<Option<Response>, Refusal> {
    let (limits, shared) = (limits?, project.limits?);
    let key = Rules {
        scope: Scope::Key(key_id),
        rules: &limits,
    };
    let project = Rules {
        scope: Scope::Project(project.id),
        rules: &shared,
    };
    let now = state.clock.now();
    let reached = limits::check(&state.store, key, project, now).await?;
    Ok(reached.map(|reached| limit_reached(wire, &reached, now)))
}

/// `retry-after` is the whole seconds until the rule's window ends, rounded up.
fn limit_reached(wire: Wire, reached: &Reached, now: SystemTime) -> Response {
    let Reached { scope, rule } = reached;
    let left = limits::window_end(rule.window, now)
        .duration_since(now)
        .unwrap_or_default();
    let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    // The caller is not told the project's name.
    let whose = match scope {
        Scope::Key(_) => "gateway key",
        Scope::Project(_) => "project",
    };
    let message = format!("{whose} limit reached: {rule}");
    let mut response = gateway_error(wire, GatewayErrorKind::LimitExceeded, &message);
    let headers = response.headers_mut();
    headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds.max(1)));
    response
}
