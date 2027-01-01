//! Holding a request to the limits of its key and of its key's project.

use std::cmp::Reverse;
use std::time::SystemTime;

use axum::http::header::{self, HeaderValue};
use axum::response::Response;

use super::Refusal;
use crate::AppState;
use crate::limits::{self, LimitRule, Metric, Reached, Rules, Watched, Window};
use crate::refusals::Reason;
use crate::store::{FoundProject, Scope, StoreError};
use crate::wire::{GatewayErrorKind, Wire, gateway_error};

/// The refusal of a key that has reached one of its limits, or of one that
/// made a request that could not be counted, and of a project's keys that
/// share either. So is a key whose use is limited by more than requests while
/// its replies leave no memory to count it. Nothing is recorded for it, so it does not count against
/// them. A reached limit is answered before a stop.
pub(super) async fn over_limit(
    state: &AppState,
    key_id: i64,
    limits: Result<Vec<LimitRule>, StoreError>,
    key_uncounted: Option<SystemTime>,
    project: FoundProject,
    wire: Wire,
) -> Result<Option<(Response, Reason)>, Refusal> {
    let (limits, shared) = (limits?, project.limits?);
    let of_key = Scope::Key(key_id);
    let of_project = Scope::Project(project.id);
    let key = Rules {
        scope: of_key,
        rules: &limits,
    };
    let project_rules = Rules {
        scope: of_project,
        rules: &shared,
    };
    let now = state.clock.now();
    if let Some(reached) = limits::check(&state.store, key, project_rules, now).await? {
        return Ok(Some((limit_reached(wire, &reached, now), Reason::Limit)));
    }
    // Each only with its own setting and its own rules: the key's stop is not
    // the project's, nor the other way round.
    let watched: Vec<Watched> = [
        key_uncounted.map(|since| Watched {
            scope: of_key,
            rules: &limits,
            since,
        }),
        project.uncounted_since.map(|since| Watched {
            scope: of_project,
            rules: &shared,
            since,
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    let stopped_rules = limits::stops(&state.store, &watched, now).await?;
    let chosen = watched
        .into_iter()
        .zip(stopped_rules)
        .filter_map(|(watch, stop)| Some((watch.scope, stop?.rule)))
        .min_by_key(|(scope, rule)| {
            let shared = matches!(scope, Scope::Project(_));
            (Reverse(limits::window_end(rule.window, now)), shared)
        });
    if let Some((scope, rule)) = chosen {
        let refused = stopped(wire, scope, &rule, now);
        return Ok(Some((refused, Reason::Uncounted)));
    }
    let mut rules = limits.iter().chain(&shared);
    let counts_use = rules.any(|rule| rule.metric != Metric::Requests);
    Ok((counts_use && state.load.is_short(key_id)).then(|| {
        let message = "gateway key limit reached: no memory is left to count the use of \
                       its large replies";
        (for_a_moment(wire, message), Reason::Parallel)
    }))
}

/// The refusal of a request while as many as the config allows are under way.
pub(super) fn too_many(wire: Wire, scope: Scope, cap: u32) -> Response {
    let count = match cap {
        1 => "1 request".to_string(),
        many => format!("{many} requests"),
    };
    let message = format!("{} limit reached: {count} at a time", whose(scope));
    for_a_moment(wire, &message)
}

/// A refusal because of what is under way. That may end at any moment, so
/// `retry-after` is the least there is.
fn for_a_moment(wire: Wire, message: &str) -> Response {
    let mut response = gateway_error(wire, GatewayErrorKind::LimitExceeded, message);
    let headers = response.headers_mut();
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

/// `retry-after` is the whole seconds until the rule's window ends, rounded up.
fn limit_reached(wire: Wire, reached: &Reached, now: SystemTime) -> Response {
    let Reached { scope, rule } = reached;
    let message = format!("{} limit reached: {rule}", whose(*scope));
    refuse(wire, message, rule.window, now)
}

/// The refusal of a key, or of a project's keys, because a request could not
/// be counted toward one of its rules.
fn stopped(wire: Wire, scope: Scope, rule: &LimitRule, now: SystemTime) -> Response {
    let message = format!(
        "{} stopped: a request could not be counted toward its limit {rule}",
        whose(scope)
    );
    refuse(wire, message, rule.window, now)
}

/// The project is named as one, so the caller learns no name of it.
fn whose(scope: Scope) -> &'static str {
    match scope {
        Scope::Key(_) => "gateway key",
        Scope::Project(_) => "project",
    }
}

fn refuse(wire: Wire, message: String, window: Window, now: SystemTime) -> Response {
    let left = limits::window_end(window, now)
        .duration_since(now)
        .unwrap_or_default();
    let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    let mut response = gateway_error(wire, GatewayErrorKind::LimitExceeded, &message);
    let headers = response.headers_mut();
    headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds.max(1)));
    response
}
