//! The `[metrics]` table: the port a collector reads from.

use std::net::{Ipv4Addr, SocketAddr};

use serde::Deserialize;

use super::{ConfigError, UiConfig};

const DEFAULT_PORT: u16 = 8062;

/// The table as the file spells it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawMetrics {
    listen: Option<String>,
    #[serde(default)]
    allow_non_loopback: bool,
}

/// Where to listen, or `None` without the table.
pub(crate) fn read(
    raw: Option<RawMetrics>,
    gateway: SocketAddr,
    ui: &UiConfig,
) -> Result<Option<SocketAddr>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let wrong = |why| Err(ConfigError::Range("metrics.listen", why));
    let listen = match raw.listen.map(|value| value.parse::<SocketAddr>()) {
        None => SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)),
        Some(Ok(listen)) => listen,
        Some(Err(_)) => return wrong("an address such as 127.0.0.1:8062"),
    };
    // It asks for no key, so it is not opened to others by mistake.
    if !listen.ip().is_loopback() && !raw.allow_non_loopback {
        return wrong("a loopback address, unless `metrics.allow_non_loopback` is true");
    }
    // Port 0 is a different one each time.
    let same = |other: SocketAddr| listen.port() != 0 && listen.port() == other.port();
    if same(gateway) || (ui.enabled && same(ui.listen)) {
        return wrong("on another port than `listen` and `ui.listen`");
    }
    Ok(Some(listen))
}

#[cfg(test)]
mod tests;
