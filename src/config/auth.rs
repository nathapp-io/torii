//! The setting that says how the credential is sent.

use super::AuthStyle;

pub(super) fn auth_style(value: &str) -> Option<AuthStyle> {
    match value {
        "mirror" => Some(AuthStyle::Mirror),
        "bearer" => Some(AuthStyle::Bearer),
        "x-api-key" => Some(AuthStyle::XApiKey),
        "chatgpt" => Some(AuthStyle::ChatGpt),
        "none" => Some(AuthStyle::None),
        _ => value
            .strip_prefix("header:")
            .filter(|name| is_header_name(name))
            .map(|name| AuthStyle::Header(name.to_string())),
    }
}

/// An HTTP field name: a non-empty token (RFC 9110, section 5.6.2).
fn is_header_name(name: &str) -> bool {
    let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    !name.is_empty() && name.chars().all(token)
}
