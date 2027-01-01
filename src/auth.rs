//! The caller's gateway key and the provider credential that replaces it.

use axum::http::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use zeroize::Zeroizing;

use crate::config::AuthStyle;

const GATEWAY_KEY_PREFIX: &str = "torii_";
/// The characters after the prefix: 32 random bytes as base64url.
const GATEWAY_KEY_RANDOM: usize = 43;
const GATEWAY_HEADER_PREFIX: &str = "x-torii-";
const X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");
const X_GOOG_API_KEY: HeaderName = HeaderName::from_static("x-goog-api-key");
/// The header that names a ChatGPT account.
pub const CHATGPT_ACCOUNT_ID: HeaderName = HeaderName::from_static("chatgpt-account-id");

/// The header a caller sent its key in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyHeader {
    Bearer,
    XApiKey,
    XGoogApiKey,
}

impl KeyHeader {
    const ALL: [Self; 3] = [Self::Bearer, Self::XApiKey, Self::XGoogApiKey];

    fn name(self) -> HeaderName {
        match self {
            Self::Bearer => AUTHORIZATION,
            Self::XApiKey => X_API_KEY,
            Self::XGoogApiKey => X_GOOG_API_KEY,
        }
    }

    /// The key inside one value of this header, if it holds one.
    fn key_in(self, value: &HeaderValue) -> Option<&str> {
        let value = value.to_str().ok()?;
        let key = match self {
            Self::Bearer => {
                let (scheme, token) = value.split_once(' ')?;
                scheme.eq_ignore_ascii_case("bearer").then_some(token)?
            }
            Self::XApiKey | Self::XGoogApiKey => value,
        };
        Some(key.trim()).filter(|key| !key.is_empty())
    }
}

/// Why a credential could not be added. Never carries the secret.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum CredentialError {
    #[error("stored secret is not usable as a header value")]
    UnusableSecret,
    #[error("configured credential header name is not valid")]
    BadHeaderName,
    #[error("this provider takes a ChatGPT sign-in, not a stored secret")]
    ChatGptSignIn,
}

/// Deliberately not `Debug`: it holds a secret.
pub struct CallerKey {
    pub secret: String,
    pub header: KeyHeader,
}

/// The caller's key. A `torii_` value wins over any other; otherwise the first
/// of `authorization`, `x-api-key` and `x-goog-api-key` that holds a value.
pub fn extract_caller_key(headers: &HeaderMap) -> Option<CallerKey> {
    let found = || {
        KeyHeader::ALL.into_iter().flat_map(|header| {
            headers
                .get_all(header.name())
                .iter()
                .filter_map(move |value| Some((header, header.key_in(value)?)))
        })
    };
    let (header, secret) = found()
        .find(|(_, key)| key.starts_with(GATEWAY_KEY_PREFIX))
        .or_else(|| found().next())?;
    Some(CallerKey {
        secret: secret.to_string(),
        header,
    })
}

/// Whether `text` has the form of a gateway key. What has not is no key, and
/// need not be looked up.
pub fn is_gateway_key(text: &str) -> bool {
    text.strip_prefix(GATEWAY_KEY_PREFIX).is_some_and(|random| {
        let allowed = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || c == b'_';
        random.len() == GATEWAY_KEY_RANDOM && random.bytes().all(allowed)
    })
}

/// Removes everything addressed to the gateway before a request is forwarded.
pub fn strip_caller_headers(headers: &mut HeaderMap) {
    // `HeaderName` is always lower case, so the prefix match needs no folding.
    let own: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with(GATEWAY_HEADER_PREFIX))
        .cloned()
        .collect();
    for name in own.into_iter().chain(KeyHeader::ALL.map(KeyHeader::name)) {
        headers.remove(name);
    }
}

/// Adds the provider credential in the configured style. On an error `headers`
/// is left unchanged, and the request must not be forwarded: upstream would
/// refuse it and the account would look bad.
pub fn apply_credential(
    headers: &mut HeaderMap,
    style: &AuthStyle,
    used: KeyHeader,
    secret: &str,
) -> Result<(), CredentialError> {
    let header = match style {
        AuthStyle::Mirror => used,
        AuthStyle::Bearer => KeyHeader::Bearer,
        AuthStyle::XApiKey => KeyHeader::XApiKey,
        AuthStyle::Header(name) => {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| CredentialError::BadHeaderName)?;
            return insert_sensitive(headers, name, secret);
        }
        // A sign-in's tokens are not applied from a stored API key.
        AuthStyle::ChatGpt => return Err(CredentialError::ChatGptSignIn),
        AuthStyle::None => return Ok(()),
    };
    match header {
        KeyHeader::Bearer => insert_sensitive(headers, header.name(), &bearer(secret)),
        KeyHeader::XApiKey | KeyHeader::XGoogApiKey => {
            insert_sensitive(headers, header.name(), secret)
        }
    }
}

/// Sets a sign-in's two headers: the bearer token and the account's id. The
/// caller's own `chatgpt-account-id` is replaced. On an error `headers` is
/// left unchanged.
pub fn apply_chatgpt(
    headers: &mut HeaderMap,
    access_token: &str,
    account_id: &str,
) -> Result<(), CredentialError> {
    let mut bearer = HeaderValue::from_str(&bearer(access_token))
        .map_err(|_| CredentialError::UnusableSecret)?;
    let mut account =
        HeaderValue::from_str(account_id).map_err(|_| CredentialError::UnusableSecret)?;
    bearer.set_sensitive(true);
    account.set_sensitive(true);
    headers.insert(AUTHORIZATION, bearer);
    headers.insert(CHATGPT_ACCOUNT_ID, account);
    Ok(())
}

/// The header's own copy cannot be wiped; this one is.
fn bearer(secret: &str) -> Zeroizing<String> {
    Zeroizing::new(["Bearer ", secret].concat())
}

fn insert_sensitive(
    headers: &mut HeaderMap,
    name: HeaderName,
    value: &str,
) -> Result<(), CredentialError> {
    let mut value = HeaderValue::from_str(value).map_err(|_| CredentialError::UnusableSecret)?;
    value.set_sensitive(true);
    headers.insert(name, value);
    Ok(())
}

#[cfg(test)]
mod tests;
