//! What an account's secret opens and a gateway key does not.

use axum::http::{HeaderMap, Method};

use super::Refusal;
use super::forward::upstream_url;
use crate::config::{AuthStyle, ProviderConfig};
use crate::wire::GatewayErrorKind;

/// The only part of a ChatGPT provider that a gateway key may reach.
const CODEX_PREFIX: &str = "/backend-api/codex/";
/// Some servers take the method from one of these.
const METHOD_OVERRIDES: [&str; 3] = [
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
];

/// Refuses a call that the provider's `allow_paths` does not name.
pub(super) fn reachable(
    provider: &ProviderConfig,
    method: &Method,
    rest: &str,
    headers: &HeaderMap,
) -> Result<(), Refusal> {
    let forbidden = |message| Err(Refusal::new(GatewayErrorKind::Forbidden, message));
    let allowed = &provider.allow_paths;
    // The access token opens the whole ChatGPT account, which a gateway key
    // must not: only the Codex backend is reachable, whatever the config says.
    let elsewhere = || {
        let url = upstream_url(&provider.base_url, rest, None);
        !url.path().starts_with(CODEX_PREFIX)
    };
    if !allowed.allows(method, rest) || (provider.auth == AuthStyle::ChatGpt && elsewhere()) {
        return forbidden("that path is not allowed for this provider");
    }
    let overridden = METHOD_OVERRIDES
        .iter()
        .any(|name| headers.contains_key(*name));
    if !allowed.is_every() && overridden {
        return forbidden("a header that names another method is not allowed for this provider");
    }
    Ok(())
}
