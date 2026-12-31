//! Which paths of a provider a gateway key reaches. An account's secret opens
//! all of them, and most have nothing to do with running a model.

use axum::http::Method;

use crate::proxy::FORWARDED_METHODS;
use crate::proxy::forward::normalise_rest;

/// The word for the calls in `INFERENCE`.
const INFERENCE_WORD: &str = "inference";

/// What a path ends in. Before it may come what a base URL leaves to the
/// caller, up to a version or a name in `ROOTS`.
const INFERENCE: [(Method, &str); 8] = [
    (Method::POST, "messages"),
    (Method::POST, "messages/count_tokens"),
    (Method::POST, "chat/completions"),
    (Method::POST, "responses"),
    (Method::POST, "responses/input_tokens"),
    // Shortens a long conversation that comes with the request.
    (Method::POST, "responses/compact"),
    (Method::POST, "embeddings"),
    (Method::GET, "models"),
];

/// Below these some providers have OpenAI's API without a version.
const ROOTS: [&str; 2] = ["openai", "codex"];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Allowed {
    Inference,
    /// A path and what is below it, for one method or for all.
    Under {
        method: Option<Method>,
        path: String,
    },
}

/// The `allow_paths` of a provider. The default allows every path.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AllowPaths(Option<Vec<Allowed>>);

impl AllowPaths {
    /// Whether the setting is absent.
    pub fn is_every(&self) -> bool {
        self.0.is_none()
    }

    /// Whether `rest`, the path after the provider id as `normalise_rest`
    /// accepts it, may be called. It is compared as it is written: what is
    /// spelled in another way is not allowed.
    pub fn allows(&self, method: &Method, rest: &str) -> bool {
        let Some(allowed) = &self.0 else {
            return true;
        };
        if rest.split('/').any(goes_up) {
            return false;
        }
        let rest = rest.trim_end_matches('/');
        allowed.iter().any(|entry| match entry {
            Allowed::Inference => INFERENCE
                .iter()
                .any(|(of, end)| of == method && ends_in(rest, end)),
            Allowed::Under { method: of, path } => {
                of.as_ref().is_none_or(|of| of == method) && is_under(rest, path)
            }
        })
    }
}

/// Whether `path` is `end`, alone or right after a version. Below anything else
/// the same word may name what is stored, as in `v1/threads/x/messages`.
fn ends_in(path: &str, end: &str) -> bool {
    let Some(before) = path.strip_suffix(end) else {
        return false;
    };
    let Some(before) = before.strip_suffix('/') else {
        return before.is_empty();
    };
    let last = before.rsplit('/').next().unwrap_or_default();
    ROOTS.contains(&last) || is_version(last)
}

/// `v1`, `v4` or `v1beta`.
fn is_version(segment: &str) -> bool {
    segment
        .strip_prefix('v')
        .is_some_and(|number| number.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether a server that cuts a segment at its semicolon reads `.` or `..`.
fn goes_up(segment: &str) -> bool {
    let after = segment.trim_start_matches('.');
    let dots = segment.len() - after.len();
    let cut = after.starts_with(';') || after.to_ascii_lowercase().starts_with("%3b");
    (1..=2).contains(&dots) && cut
}

/// Compares whole segments.
fn is_under(path: &str, above: &str) -> bool {
    path.strip_prefix(above)
        .is_some_and(|below| below.is_empty() || below.starts_with('/'))
}

/// The setting as the file spells it. The error is the reason, without the
/// value.
pub(super) fn read(raw: Option<Vec<String>>) -> Result<AllowPaths, &'static str> {
    let Some(raw) = raw else {
        return Ok(AllowPaths(None));
    };
    if raw.is_empty() {
        return Err("must name at least one path; leave it out to allow every path");
    }
    let entries: Option<Vec<Allowed>> = raw.iter().map(|entry| allowed(entry)).collect();
    entries.map(|entries| AllowPaths(Some(entries))).ok_or(
        "must hold `inference` or paths such as v1/audio without wildcards, each path with a method such as POST \
         and a space before it if only that one is allowed",
    )
}

fn allowed(entry: &str) -> Option<Allowed> {
    if entry == INFERENCE_WORD {
        return Some(Allowed::Inference);
    }
    let (method, path) = match entry.split_once(' ') {
        None => (None, entry),
        Some((name, path)) => {
            let known = FORWARDED_METHODS.iter().find(|of| of.as_str() == name)?;
            (Some(known.clone()), path)
        }
    };
    // Written with a slash at either end or without.
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    // A method alone would read as a path that no provider has.
    let is_method = FORWARDED_METHODS.iter().any(|of| of.as_str() == path);
    // The word is taken only as it is, and nothing stands for other text.
    let is_word = path.eq_ignore_ascii_case(INFERENCE_WORD);
    let written = path.bytes().all(|b| b.is_ascii_graphic()) && !path.contains(['?', '#', '*']);
    if path.is_empty() || is_method || is_word || !written {
        return None;
    }
    let path = normalise_rest(path).ok()?;
    Some(Allowed::Under { method, path })
}

#[cfg(test)]
mod tests;
