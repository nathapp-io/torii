//! What may be forwarded: the path under a provider and the headers each way.

use axum::http::header::{self, HeaderMap, HeaderName};
use url::Url;

use crate::auth::strip_caller_headers;

/// The path after the provider id could not be forwarded safely.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the request path is not allowed")]
pub struct BadPath;

/// Accepts the raw, still percent-encoded path after the provider id and returns
/// it unchanged, or refuses it. What is accepted means the same to the gateway,
/// which picks the wire format from it, and to the provider, which receives it.
pub fn normalise_rest(raw: &str) -> Result<String, BadPath> {
    let first = raw.split('/').next().unwrap_or_default();
    if raw.starts_with('/') || raw.contains("//") || first.contains(':') {
        return Err(BadPath);
    }
    if raw.chars().any(|c| c == '\\' || c.is_control()) {
        return Err(BadPath);
    }
    let decoded = decoded_shape(raw.as_bytes())?;
    if decoded
        .split(|&byte| byte == b'/')
        .any(|segment| segment == b"." || segment == b"..")
    {
        return Err(BadPath);
    }
    if raw.split('/').any(goes_up) {
        return Err(BadPath);
    }
    Ok(raw.to_string())
}

/// Whether a server that cuts a segment at its semicolon reads `.` or `..`.
fn goes_up(segment: &str) -> bool {
    let after = segment.trim_start_matches('.');
    let dots = segment.len() - after.len();
    let cut = after.starts_with(';') || after.to_ascii_lowercase().starts_with("%3b");
    (1..=2).contains(&dots) && cut
}

/// The path as a provider that decodes it would split it into segments. Escapes
/// of unreserved characters and of either slash are refused: they spell one path
/// in two ways.
fn decoded_shape(mut rest: &[u8]) -> Result<Vec<u8>, BadPath> {
    let mut shape = Vec::with_capacity(rest.len());
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        if byte != b'%' {
            shape.push(byte);
            continue;
        }
        let (&[high, low], tail) = rest.split_first_chunk::<2>().ok_or(BadPath)?;
        rest = tail;
        let value = hex(high)? * 16 + hex(low)?;
        let unreserved = value.is_ascii_alphanumeric() || b"-._~".contains(&value);
        if unreserved || b"/\\".contains(&value) || value.is_ascii_control() {
            return Err(BadPath);
        }
        // Other escapes stay opaque.
        shape.push(b'%');
    }
    Ok(shape)
}

fn hex(digit: u8) -> Result<u8, BadPath> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
        .ok_or(BadPath)
}

/// Whether `marker` is in `text`, a path or a query, once its percent code is read, also code within
/// code: whoever decodes it in the end must not find it. `marker` holds no hex
/// digit, so reading code never takes it apart.
pub fn holds(text: &str, marker: &str) -> bool {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let mut read: Vec<u8> = Vec::with_capacity(text.len());
    for byte in text.bytes() {
        read.push(byte);
        // What a code stands for may end another one.
        while let [.., b'%', high, low] = read[..]
            && let (Some(high), Some(low)) = (digit(high), digit(low))
        {
            read.truncate(read.len() - 3);
            read.push((high * 16 + low) as u8);
        }
    }
    read.windows(marker.len())
        .any(|part| part == marker.as_bytes())
}

/// The provider's base path, then `rest`, then the caller's query.
pub fn upstream_url(base: &Url, rest: &str, query: Option<&str>) -> Url {
    let mut url = base.clone();
    url.set_path(&format!("{}/{rest}", base.path().trim_end_matches('/')));
    url.set_query(query);
    url
}

const PROXY_HEADERS: [&str; 10] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-proto",
    "x-real-ip",
    "x-client-ip",
    "x-cluster-client-ip",
    "true-client-ip",
    "cf-connecting-ip",
];

const HOP_BY_HOP: [HeaderName; 7] = [
    header::CONNECTION,
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

fn connection_options(headers: &HeaderMap) -> impl Iterator<Item = HeaderName> + '_ {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
}

/// Says not to send the request again. The SDKs of OpenAI and Anthropic keep to
/// it, and Anthropic sends it with every reply that another try would not
/// change, such as the 401 of a key it refuses.
pub(super) const SHOULD_RETRY: &str = "x-should-retry";
/// Beside `SHOULD_RETRY`, torii's own word for why: a provider may have done
/// the work, and may bill for it. So a torii that this one stands behind does
/// not give the request to another account either.
pub(super) const MAYBE_DONE: &str = "x-torii-maybe-done";

/// Whether the header is there with this value, for the caller and not for the
/// one connection.
fn says(headers: &HeaderMap, name: &str, value: &[u8]) -> bool {
    headers
        .get_all(name)
        .iter()
        .flat_map(|given| given.as_bytes().split(|byte| *byte == b','))
        .any(|given| given.trim_ascii().eq_ignore_ascii_case(value))
        && !connection_options(headers).any(|option| option == name)
}

/// Whether the reply says not to send the request again with the same
/// credentials.
pub(super) fn retry_forbidden(headers: &HeaderMap) -> bool {
    says(headers, SHOULD_RETRY, b"false")
}

/// Whether a torii marked the reply: the request may have been done.
pub(super) fn maybe_done(headers: &HeaderMap) -> bool {
    retry_forbidden(headers) && says(headers, MAYBE_DONE, b"true")
}

/// Removes the headers that belong to one connection, including any that the
/// `Connection` header names.
fn remove_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<_> = connection_options(headers).collect();
    for name in named.iter().chain(&HOP_BY_HOP) {
        headers.remove(name);
    }
    headers.remove("keep-alive");
}

/// Leaves only what the provider should see of the caller's headers.
pub fn filter_request_headers(headers: &mut HeaderMap) {
    remove_hop_by_hop(headers);
    headers.remove(header::HOST);
    headers.remove(header::CONTENT_LENGTH);
    for name in PROXY_HEADERS {
        headers.remove(name);
    }
    strip_caller_headers(headers);
}

pub fn filter_response_headers(headers: &mut HeaderMap) {
    remove_hop_by_hop(headers);
}

#[cfg(test)]
mod tests;
