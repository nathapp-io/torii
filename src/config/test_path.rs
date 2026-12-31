//! The setting that says where an account's secret can be tried out.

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

#[cfg(test)]
mod tests;
