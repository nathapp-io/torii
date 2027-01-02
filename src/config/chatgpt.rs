//! The `[chatgpt]` table: the client id a sign-in uses and the issuer it talks
//! to, and the provider those sign-ins are for. All of it has a default, so
//! that signing in needs no setting.

use std::collections::HashMap;

use serde::Deserialize;
use url::Url;

use super::{
    AllowPaths, AuthStyle, ConfigError, DEFAULT_IDLE_TIMEOUT_SECS, ProviderConfig, WireSetting,
    is_loopback,
};

/// The issuer used when the file names none.
const DEFAULT_ISSUER: &str = "https://auth.openai.com";
/// The public client id of the Codex CLI, whose sign-in this is. It names the
/// application, not a user, and is no secret.
pub const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// The provider that is there without a table in the file.
pub(super) const CODEX_PROVIDER: &str = "openai-codex";
const CODEX_BASE_URL: &str = "https://chatgpt.com";
const CLIENT_ID_MAX_CHARS: usize = 128;

/// The settings a ChatGPT sign-in reads. The defaults are the Codex CLI's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatGptConfig {
    pub client_id: String,
    pub issuer: Url,
}

/// The `[chatgpt]` table as the file spells it.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawChatGpt {
    client_id: Option<String>,
    issuer: Option<String>,
}

/// The table's settings. An error names the setting and never repeats a value.
pub(crate) fn read(raw: Option<RawChatGpt>) -> Result<ChatGptConfig, ConfigError> {
    let raw = raw.unwrap_or_default();
    let client_id = raw
        .client_id
        .map(|value| {
            is_client_id(&value)
                .then_some(value)
                .ok_or(ConfigError::ChatGpt(
                    "chatgpt.client_id",
                    "must be 1 to 128 visible ASCII characters without a space",
                ))
        })
        .transpose()?
        .unwrap_or_else(|| CODEX_CLIENT_ID.to_string());
    let issuer = issuer(raw.issuer.as_deref().unwrap_or(DEFAULT_ISSUER))?;
    Ok(ChatGptConfig { client_id, issuer })
}

/// The built-in provider. Without an account it serves nothing.
pub(super) fn codex() -> ProviderConfig {
    ProviderConfig {
        id: CODEX_PROVIDER.to_string(),
        base_url: Url::parse(CODEX_BASE_URL).expect("a constant URL"),
        wire: WireSetting::Auto,
        auth: AuthStyle::ChatGpt,
        idle_timeout_secs: DEFAULT_IDLE_TIMEOUT_SECS,
        user_agent: None,
        prices: HashMap::new(),
        allow_paths: AllowPaths::default(),
        test_path: None,
        disable_revoked: false,
        quota_path: None,
        emptiest_first: false,
        built_in: true,
    }
}

/// Visible ASCII, without a space, 1 to 128 characters.
fn is_client_id(value: &str) -> bool {
    (1..=CLIENT_ID_MAX_CHARS).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Like a provider's `base_url`, with no `allow_insecure_http`. An error names
/// the setting and never repeats a value.
fn issuer(value: &str) -> Result<Url, ConfigError> {
    let invalid = |reason| ConfigError::ChatGpt("chatgpt.issuer", reason);
    let url = Url::parse(value).map_err(|_| invalid("must be a URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid("must use http or https"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("must not contain a user name or password"));
    }
    if url.scheme() == "http" && !is_loopback(&url) {
        return Err(invalid(
            "uses http to a host that is not loopback; use https",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("must not contain a query or fragment"));
    }
    Ok(without_trailing_slash(url))
}

/// A trailing slash makes no difference to the issuer.
fn without_trailing_slash(mut url: Url) -> Url {
    let trimmed = url.path().trim_end_matches('/').to_string();
    if url.path() != trimmed {
        let path = if trimmed.is_empty() {
            "/".to_string()
        } else {
            trimmed
        };
        url.set_path(&path);
    }
    url
}

#[cfg(test)]
mod tests;
