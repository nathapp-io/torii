//! The rules of the names that an operator gives.

use super::ApiError;

const NAME_MAX_CHARS: usize = 64;
pub(crate) const PROJECT_NAME_RULE: &str =
    "`name` must be 1 to 64 characters of a-z 0-9 . _ -, the first a letter or digit";

/// A key label or account name: 1 to 64 of `a-z`, `0-9`, `.`, `_` and `-`.
pub(crate) fn check_name(field: &str, value: &str) -> Result<(), ApiError> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c);
    if (1..=NAME_MAX_CHARS).contains(&value.len()) && value.chars().all(allowed) {
        return Ok(());
    }
    let message = format!("`{field}` must be 1 to {NAME_MAX_CHARS} characters of a-z 0-9 . _ -");
    Err(ApiError::invalid(message))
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
