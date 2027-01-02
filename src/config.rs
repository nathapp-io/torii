//! Loading and validating the TOML config file. The file holds no secrets, and
//! error messages never echo configured values in case one was put there anyway.

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use axum::http::HeaderValue;
use serde::Deserialize;
use url::{Host, Url};

use crate::pool::Choice;
use crate::wire::Wire;

mod alerts;
mod auth;
mod chatgpt;
mod file;
mod ledger;
mod load;
mod metrics;
mod paths;
mod prefer;
mod price;
mod proxies;
mod stop;
mod test_path;
mod ui;
pub use alerts::AlertsConfig;
pub use chatgpt::{CODEX_CLIENT_ID, ChatGptConfig};
pub use ledger::LedgerConfig;
pub use load::{LoadConfig, MAX_PARALLEL};
pub use paths::AllowPaths;
pub use price::{Price, Tier};
pub use proxies::TrustedProxies;
pub use stop::StopConfig;
pub use ui::UiConfig;

const DEFAULT_PORT: u16 = 8060;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 600;
const USER_AGENT_MAX_CHARS: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file {}: {cause}", path.display())]
    Read {
        path: PathBuf,
        cause: std::io::Error,
    },
    #[error("config file {} is not a regular file", path.display())]
    NotAFile { path: PathBuf },
    #[error("config file {} is larger than 1 MB", path.display())]
    TooLarge { path: PathBuf },
    #[error("reading config file {} took more than 5 seconds", path.display())]
    Slow { path: PathBuf },
    #[error("invalid config: {0}")]
    Syntax(String),
    #[error("invalid config: `listen` must be an address such as 127.0.0.1:8060")]
    Listen,
    #[error("invalid config: `ui.listen` must be a loopback address such as 127.0.0.1:8061")]
    UiListen,
    #[error("invalid config: `ui.listen` and `listen` must use different ports")]
    UiPort,
    #[error("invalid config: `{0}` must be {1}")]
    Range(&'static str, &'static str),
    #[error("invalid config: `trusted_proxies` must be addresses or networks, no host bits set")]
    TrustedProxies,
    #[error("invalid config: `{0}` {1}")]
    ChatGpt(&'static str, &'static str),
    #[error("invalid config: provider id `{0}` must match ^[a-z0-9][a-z0-9-]*$")]
    ProviderId(String),
    #[error("invalid config: provider `{provider}`: `{field}` {reason}")]
    Provider {
        provider: String,
        field: &'static str,
        reason: &'static str,
    },
}

/// How the wire format of a request is decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireSetting {
    Auto,
    Fixed(Wire),
}

/// How the real credential is sent upstream.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AuthStyle {
    Mirror,
    Bearer,
    XApiKey,
    Header(String),
    ChatGpt,
    None,
}

#[derive(Clone, Debug)]
pub struct ProviderConfig {
    pub id: String,
    pub base_url: Url,
    pub wire: WireSetting,
    pub auth: AuthStyle,
    pub idle_timeout_secs: u64,
    /// Sent upstream in place of the caller's `user-agent`.
    pub user_agent: Option<HeaderValue>,
    pub prices: HashMap<String, Price>,
    pub allow_paths: AllowPaths,
    /// Where `torii account test` sends its request, below `base_url`.
    pub test_path: Option<String>,
    /// Whether an account goes out of use once its key is refused there.
    pub disable_revoked: bool,
    /// Where opencode says how full the limits of an account are, below
    /// `base_url`.
    pub quota_path: Option<String>,
    /// Whether a request that is bound to no account goes to the emptiest one,
    /// and not to the first in the order set.
    pub emptiest_first: bool,
    /// Not from the file: a provider torii has without being told.
    pub built_in: bool,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub listen: SocketAddr,
    pub ui: UiConfig,
    pub stop: StopConfig,
    pub load: LoadConfig,
    pub ledger: LedgerConfig,
    pub alerts: AlertsConfig,
    /// Where a collector reads; nowhere when `None`.
    pub metrics: Option<SocketAddr>,
    pub trusted_proxies: TrustedProxies,
    pub chatgpt: ChatGptConfig,
    pub providers: BTreeMap<String, ProviderConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    listen: Option<String>,
    #[serde(default)]
    ui: ui::RawUi,
    stop: Option<stop::RawStop>,
    load: Option<load::RawLoad>,
    ledger: Option<ledger::RawLedger>,
    alerts: Option<alerts::RawAlerts>,
    metrics: Option<metrics::RawMetrics>,
    trusted_proxies: Option<Vec<String>>,
    chatgpt: Option<chatgpt::RawChatGpt>,
    #[serde(default)]
    providers: BTreeMap<String, RawProvider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProvider {
    base_url: String,
    wire: Option<String>,
    auth: Option<String>,
    idle_timeout_secs: Option<u64>,
    user_agent: Option<String>,
    #[serde(default)]
    allow_insecure_http: bool,
    #[serde(default)]
    prices: HashMap<String, Price>,
    allow_paths: Option<Vec<String>>,
    test_path: Option<String>,
    disable_revoked: Option<bool>,
    quota_path: Option<String>,
    prefer: Option<String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        Config::parse(&file::read(path)?)
    }

    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let raw: RawConfig = toml::from_str(text).map_err(|error| syntax_error(text, &error))?;
        let listen = match raw.listen {
            Some(value) => value.parse().map_err(|_| ConfigError::Listen)?,
            None => SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)),
        };
        let ui = ui::read(raw.ui, listen)?;
        let stop = stop::read(raw.stop)?;
        let load = load::read(raw.load)?;
        let ledger = ledger::read(raw.ledger)?;
        let alerts = alerts::read(raw.alerts)?;
        let metrics = metrics::read(raw.metrics, listen, &ui)?;
        let trusted_proxies = proxies::read(raw.trusted_proxies)?;
        let chatgpt = chatgpt::read(raw.chatgpt)?;
        let mut providers: BTreeMap<_, _> = raw
            .providers
            .into_iter()
            .map(|(id, raw)| Ok((id.clone(), provider(id, raw)?)))
            .collect::<Result<_, ConfigError>>()?;
        // The file's own table of this name replaces it whole.
        providers
            .entry(chatgpt::CODEX_PROVIDER.to_string())
            .or_insert_with(chatgpt::codex);
        Ok(Config {
            listen,
            ui,
            stop,
            load,
            ledger,
            alerts,
            metrics,
            trusted_proxies,
            chatgpt,
            providers,
        })
    }
}

impl ProviderConfig {
    /// Where and how the accounts' own limits are asked for, as a number to
    /// compare: what was said elsewhere is not about these accounts.
    pub fn quota_source(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        (&self.base_url, &self.auth, &self.quota_path).hash(&mut hasher);
        hasher.finish()
    }

    /// How the pool chooses among the accounts.
    pub fn choice(&self) -> Choice {
        Choice {
            source: self.quota_source(),
            emptiest: self.emptiest_first,
        }
    }
}

impl Config {
    /// Names the providers of which a gateway key reaches every path, unless
    /// there is no credential that this would open. A ChatGPT provider is held
    /// to the Codex paths without a setting.
    pub(crate) fn open_paths_warning(&self) -> Option<String> {
        let open = self.providers.values().filter(|provider| {
            let closed = matches!(provider.auth, AuthStyle::ChatGpt | AuthStyle::None);
            provider.allow_paths.is_every() && !closed
        });
        let ids: Vec<&str> = open.map(|provider| provider.id.as_str()).collect();
        (!ids.is_empty()).then(|| {
            format!(
                "gateway keys reach every path of {}, not only those that run a model; \
                 set `allow_paths` in the config",
                ids.join(", ")
            )
        })
    }
}

/// The parser's message and line number, without its quote of the source line.
fn syntax_error(text: &str, error: &toml::de::Error) -> ConfigError {
    let message = without_value(error.message());
    let line = error
        .span()
        .and_then(|span| text.get(..span.start))
        .map(|before| before.matches('\n').count() + 1);
    ConfigError::Syntax(match line {
        Some(line) => format!("line {line}: {message}"),
        None => message,
    })
}

/// Type and value errors quote what was found; keep only what was expected.
fn without_value(message: &str) -> String {
    if !message.starts_with("invalid type") && !message.starts_with("invalid value") {
        return message.to_string();
    }
    match message.rsplit_once(", expected ") {
        Some((_, expected)) => format!("wrong type or value, expected {}", in_words(expected)),
        None => "wrong type or value".to_string(),
    }
}

/// The parser names types of Rust.
fn in_words(expected: &str) -> &str {
    match expected {
        // Each setting has limits of its own, which are checked after this.
        "u8" | "u16" | "u32" | "u64" | "usize" => "a whole number, not negative and not too large",
        "f64" => "a number",
        "a boolean" => "true or false",
        "a string" => "text in quotes",
        "a sequence" => "a list",
        "a map" => "a table",
        of_a_table if of_a_table.starts_with("struct ") => "a table",
        other => other,
    }
}

fn provider(id: String, raw: RawProvider) -> Result<ProviderConfig, ConfigError> {
    if !is_provider_id(&id) {
        return Err(ConfigError::ProviderId(id));
    }
    let invalid = |field, reason| ConfigError::Provider {
        provider: id.clone(),
        field,
        reason,
    };
    let base_url = Url::parse(&raw.base_url).map_err(|_| invalid("base_url", "is not a URL"))?;
    if !matches!(base_url.scheme(), "http" | "https") {
        return Err(invalid("base_url", "must use http or https"));
    }
    if !base_url.username().is_empty() || base_url.password().is_some() {
        return Err(invalid(
            "base_url",
            "must not contain a user name or password",
        ));
    }
    if base_url.scheme() == "http" && !raw.allow_insecure_http && !is_loopback(&base_url) {
        return Err(invalid(
            "base_url",
            "uses http to a host that is not loopback; use https or set allow_insecure_http = true",
        ));
    }
    if base_url.query().is_some() || base_url.fragment().is_some() {
        return Err(invalid("base_url", "must not contain a query or fragment"));
    }
    if raw.idle_timeout_secs == Some(0) {
        return Err(invalid("idle_timeout_secs", "must be at least 1"));
    }
    if let Some(fault) = raw.prices.values().find_map(Price::fault) {
        return Err(invalid("prices", fault));
    }
    let wire = match raw.wire.as_deref() {
        None => WireSetting::Auto,
        Some(value) => wire_setting(value).ok_or_else(|| {
            invalid(
                "wire",
                "must be auto, anthropic-messages, openai-chat, openai-responses or opaque",
            )
        })?,
    };
    let auth = match raw.auth.as_deref() {
        None => AuthStyle::Mirror,
        Some(value) => auth::auth_style(value).ok_or_else(|| {
            invalid(
                "auth",
                "must be mirror, bearer, x-api-key, header:<name>, chatgpt or none",
            )
        })?,
    };
    let user_agent = raw
        .user_agent
        .map(|value| {
            user_agent(&value).ok_or_else(|| {
                invalid(
                    "user_agent",
                    "must be 1 to 128 characters of visible ASCII or space",
                )
            })
        })
        .transpose()?;
    let allow_paths = paths::read(raw.allow_paths).map_err(|why| invalid("allow_paths", why))?;
    let test_path = test_path::read(raw.test_path).map_err(|why| invalid("test_path", why))?;
    let disable_revoked = test_path::revoked(raw.disable_revoked, test_path.as_deref(), &auth)
        .map_err(|why| invalid("disable_revoked", why))?;
    let quota_path =
        test_path::quota(raw.quota_path, &auth).map_err(|why| invalid("quota_path", why))?;
    let emptiest_first = prefer::emptiest(raw.prefer.as_deref(), &auth, quota_path.as_deref())
        .map_err(|why| invalid("prefer", why))?;
    Ok(ProviderConfig {
        id,
        base_url,
        wire,
        auth,
        idle_timeout_secs: raw.idle_timeout_secs.unwrap_or(DEFAULT_IDLE_TIMEOUT_SECS),
        user_agent,
        prices: raw.prices,
        allow_paths,
        test_path,
        disable_revoked,
        quota_path,
        emptiest_first,
        built_in: false,
    })
}

fn user_agent(value: &str) -> Option<HeaderValue> {
    let allowed = value.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
    let sized = (1..=USER_AGENT_MAX_CHARS).contains(&value.len());
    (allowed && sized)
        .then(|| HeaderValue::from_str(value).ok())
        .flatten()
}

/// By address, or by the name `localhost`: nothing is looked up.
fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain(name)) => name == "localhost",
        None => false,
    }
}

fn is_provider_id(id: &str) -> bool {
    let alphanumeric = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    id.starts_with(alphanumeric) && id.chars().all(|c| alphanumeric(c) || c == '-')
}

fn wire_setting(value: &str) -> Option<WireSetting> {
    let wire = match value {
        "auto" => return Some(WireSetting::Auto),
        "anthropic-messages" => Wire::AnthropicMessages,
        "openai-chat" => Wire::OpenAiChat,
        "openai-responses" => Wire::OpenAiResponses,
        "opaque" => Wire::Opaque,
        _ => return None,
    };
    Some(WireSetting::Fixed(wire))
}

#[cfg(test)]
mod tests;
