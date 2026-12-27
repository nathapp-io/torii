//! The config in use, which can be swapped while the gateway serves. Each
//! request takes the one that is current when it arrives, and keeps it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::extract::FromRef;
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::config::{Config, ConfigError, ProviderConfig};
use crate::store::Account;

/// What a request noted when it arrived, beside its config.
#[derive(Clone, Default)]
pub struct Arrival {
    /// The pool's count of secrets written, taken before the config was.
    written: u64,
    /// The config in use, as it changes. `None` outside a gateway, where
    /// nothing reloads.
    live: Option<Arc<Live>>,
}

/// How long the file may take to be read.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(5);

type Loader = Arc<dyn Fn(&Path) -> Result<Config, ConfigError> + Send + Sync>;

pub struct Live {
    /// Locked only to take or put the `Arc`, never across a wait.
    config: RwLock<Arc<Config>>,
    path: PathBuf,
    /// Held from before the file is read until it is in use, so that an older
    /// reading never replaces a newer one.
    turn: tokio::sync::Mutex<()>,
    load: Loader,
}

/// What a reload changed, by provider id. It holds no value of the config.
#[derive(Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<ChangedProvider>,
    pub removed: Vec<String>,
}

#[derive(PartialEq, Debug, Serialize, Deserialize)]
pub struct ChangedProvider {
    pub id: String,
    /// The names of the settings that changed.
    pub settings: Vec<String>,
}

/// Why a file was not taken. The config in use stays as it was.
#[derive(Debug, thiserror::Error)]
pub enum ReloadError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("`listen` was changed, which needs a restart; nothing was applied")]
    Listen,
}

impl Live {
    /// `config` is what was loaded from `path`, which later reloads read.
    pub fn new(config: Config, path: PathBuf) -> Live {
        Live {
            config: RwLock::new(Arc::new(config)),
            path,
            turn: tokio::sync::Mutex::new(()),
            load: Arc::new(Config::load),
        }
    }

    pub fn current(&self) -> Arc<Config> {
        // Nothing that holds the lock can leave the `Arc` half changed.
        let config = self.config.read().unwrap_or_else(PoisonError::into_inner);
        config.clone()
    }

    /// Reads the file again and puts it in use, whole or not at all.
    pub async fn reload(&self) -> Result<Changes, ReloadError> {
        let _turn = self.turn.lock().await;
        let new = self.read().await?;
        let old = self.current();
        // A changed one is never taken, so the one in use is still the one the
        // process started with.
        if new.listen != old.listen {
            return Err(ReloadError::Listen);
        }
        let changes = changes(&old, &new);
        if changes != Changes::default() {
            let mut config = self.config.write().unwrap_or_else(PoisonError::into_inner);
            *config = Arc::new(new);
        }
        Ok(changes)
    }

    /// A read that never returns leaves its thread behind, and no more: the
    /// next reload has its turn.
    async fn read(&self) -> Result<Config, ConfigError> {
        let (load, path) = (self.load.clone(), self.path.clone());
        let read = tokio::task::spawn_blocking(move || load(&path));
        let Ok(read) = tokio::time::timeout(READ_TIMEOUT, read).await else {
            let path = self.path.clone();
            return Err(ConfigError::Slow { path });
        };
        // Words of our own: a panic's message may quote the file.
        read.unwrap_or_else(|_| {
            Err(ConfigError::Read {
                path: self.path.clone(),
                cause: std::io::Error::other("the read did not finish"),
            })
        })
    }
}

/// How the providers of `new` differ from those of `old`.
fn changes(old: &Config, new: &Config) -> Changes {
    // Without `..`, so that a new setting cannot be left out. `listen` is the
    // caller's to compare.
    let Config {
        listen: _,
        providers: old,
    } = old;
    let Config {
        listen: _,
        providers: new,
    } = new;
    let missing_from = |from: &BTreeMap<String, ProviderConfig>,
                        of: &BTreeMap<String, ProviderConfig>| {
        let ids = of.keys().filter(|id| !from.contains_key(*id));
        ids.cloned().collect()
    };
    let changed = new.iter().filter_map(|(id, new)| {
        let settings = changed_settings(old.get(id)?, new);
        let id = id.clone();
        (!settings.is_empty()).then_some(ChangedProvider { id, settings })
    });
    Changes {
        added: missing_from(old, new),
        changed: changed.collect(),
        removed: missing_from(new, old),
    }
}

fn changed_settings(old: &ProviderConfig, new: &ProviderConfig) -> Vec<String> {
    // Without `..`, so that a new setting cannot be left out.
    let ProviderConfig {
        id: _,
        base_url,
        wire,
        auth,
        idle_timeout_secs,
        user_agent,
        prices,
    } = old;
    let settings = [
        ("base_url", *base_url != new.base_url),
        ("wire", *wire != new.wire),
        ("auth", *auth != new.auth),
        (
            "idle_timeout_secs",
            *idle_timeout_secs != new.idle_timeout_secs,
        ),
        ("user_agent", *user_agent != new.user_agent),
        ("prices", *prices != new.prices),
    ];
    let changed = settings.into_iter().filter(|(_, changed)| *changed);
    changed.map(|(name, _)| name.to_string()).collect()
}

/// What the routers are built with. `AppState` is taken from it for each
/// request, with the config that is current then.
#[derive(Clone)]
pub struct Gateway {
    /// Its `config` is replaced in every `AppState` taken from here.
    state: AppState,
    live: Arc<Live>,
}

impl Gateway {
    pub fn new(state: AppState, live: Arc<Live>) -> Gateway {
        Gateway { state, live }
    }
}

impl FromRef<Gateway> for AppState {
    fn from_ref(gateway: &Gateway) -> AppState {
        // Counted first: a secret written for a later config is then counted
        // after this, whatever happens in between.
        let written = gateway.state.pool.writes();
        AppState {
            config: gateway.live.current(),
            arrival: Arrival {
                written,
                live: Some(gateway.live.clone()),
            },
            ..gateway.state.clone()
        }
    }
}

impl AppState {
    /// Whether where `provider` of this request's config sends, or how it
    /// sends the credential, is no longer what is in use.
    pub(crate) fn superseded(&self, provider: &ProviderConfig) -> bool {
        let Some(live) = &self.arrival.live else {
            return false;
        };
        let config = live.current();
        config
            .providers
            .get(&provider.id)
            .is_none_or(|now| now.base_url != provider.base_url || now.auth != provider.auth)
    }

    /// Whether the account's secret may be meant for a destination that came
    /// after this request's: it was written since the request arrived, and the
    /// destination has changed. To be asked once the secret has been read.
    pub(crate) fn secret_is_for_elsewhere(
        &self,
        provider: &ProviderConfig,
        account: &Account,
    ) -> bool {
        self.pool.written_after(account, self.arrival.written) && self.superseded(provider)
    }
}

impl FromRef<Gateway> for Arc<Live> {
    fn from_ref(gateway: &Gateway) -> Arc<Live> {
        gateway.live.clone()
    }
}

#[cfg(test)]
mod tests;
