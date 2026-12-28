//! The web UI's port.

use std::net::{Ipv4Addr, SocketAddr};

use serde::Deserialize;

use super::ConfigError;

const DEFAULT_PORT: u16 = 8061;

/// The web UI's own port, which is off unless enabled.
#[derive(Clone, PartialEq, Debug)]
pub struct UiConfig {
    pub enabled: bool,
    pub listen: SocketAddr,
    pub allow_non_loopback: bool,
}

/// The `[ui]` table as the file spells it.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawUi {
    #[serde(default)]
    enabled: bool,
    listen: Option<String>,
    #[serde(default)]
    allow_non_loopback: bool,
}

/// A written address must be loopback also while the UI is off. The port is
/// compared only when it is on: a gateway on the UI's default port must not
/// stop loading over a UI it never turned on.
pub(crate) fn read(raw: RawUi, gateway: SocketAddr) -> Result<UiConfig, ConfigError> {
    let listen: SocketAddr = match raw.listen {
        Some(value) => value.parse().map_err(|_| ConfigError::UiListen)?,
        None => SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)),
    };
    let wildcard = listen.ip().is_unspecified();
    if !listen.ip().is_loopback() && !(raw.allow_non_loopback && wildcard) {
        return Err(ConfigError::UiListen);
    }
    // Some systems let a port be bound twice when one of the two is on every
    // address. Port 0 is a different one each time.
    if raw.enabled && listen.port() != 0 && listen.port() == gateway.port() {
        return Err(ConfigError::UiPort);
    }
    Ok(UiConfig {
        enabled: raw.enabled,
        listen,
        allow_non_loopback: raw.allow_non_loopback,
    })
}
