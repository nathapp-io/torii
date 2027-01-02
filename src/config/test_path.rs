//! The settings that say where an account's secret can be tried out, and
//! whether torii does so by itself.

use super::AuthStyle;
use crate::proxy::forward::normalise_rest;

/// The path below the base URL, without a slash before it. The error is the
/// reason, without the value.
pub(super) fn read(raw: Option<String>) -> Result<Option<String>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let path = raw.strip_prefix('/').unwrap_or(&raw);
    let written = path.bytes().all(|b| b.is_ascii_graphic()) && !path.contains(['?', '#']);
    let path = Some(path).filter(|path| written && !path.is_empty());
    path.and_then(|path| normalise_rest(path).ok())
        .map(Some)
        .ok_or("must be a path below `base_url` such as v1/models, without a query")
}

/// Where the accounts' own limits are asked for; as `read`.
pub(super) fn quota(raw: Option<String>, auth: &AuthStyle) -> Result<Option<String>, &'static str> {
    if raw.is_some() && matches!(auth, AuthStyle::ChatGpt | AuthStyle::None) {
        return Err("is for providers whose accounts have a key");
    }
    read(raw)
}

/// Whether accounts whose key is refused go out of use. Only a request to
/// `test_path` tells that a key is refused and not a caller's request.
pub(super) fn revoked(
    raw: Option<bool>,
    test_path: Option<&str>,
    auth: &AuthStyle,
) -> Result<bool, &'static str> {
    if raw != Some(true) {
        return Ok(false);
    }
    if matches!(auth, AuthStyle::ChatGpt | AuthStyle::None) {
        return Err("is for providers whose accounts have a key");
    }
    test_path.map(|_| true).ok_or("needs `test_path`")
}

#[cfg(test)]
mod tests;
