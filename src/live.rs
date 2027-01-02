//! The config in use, which can be swapped while the gateway serves. Each
//! request takes the one that is current when it arrives, and keeps it.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::extract::FromRef;
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::clock::Clock;
use crate::config::{Config, ConfigError, ProviderConfig};
use crate::stopping::Stopping;
use crate::store::Account;
use crate::ui::UiPort;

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

/// What a reload changed: providers by id, the settings that belong to no
/// provider, and what became of the UI's port. It holds no value of the config.
#[derive(Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<ChangedProvider>,
    pub removed: Vec<String>,
    #[serde(default)]
    pub settings: Vec<String>,
    #[serde(default)]
    pub ui: Option<UiChange>,
    /// What to know about the config in use, whether or not it changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiChange {
    On,
    Off,
    Moved,
}

impl UiChange {
    pub(crate) fn word(self) -> &'static str {
        match self {
            UiChange::On => "on",
            UiChange::Off => "off",
            UiChange::Moved => "moved",
        }
    }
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
    #[error("`{0}` was changed, which needs a restart; nothing was applied")]
    Listen(&'static str),
    #[error("the web UI cannot listen on {listen}: {cause}; nothing was applied")]
    Ui {
        listen: SocketAddr,
        cause: std::io::Error,
    },
}

/// A file that has been read and checked, and is not in use yet. No other one
/// is read while this is held.
pub struct Pending<'a> {
    live: &'a Live,
    config: Config,
    _turn: tokio::sync::MutexGuard<'a, ()>,
}

impl Pending<'_> {
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Puts the file in use.
    pub fn commit(self) -> Changes {
        let old = self.live.current();
        let changes = changes(&old, &self.config);
        if changes != Changes::default() || self.config.ui != old.ui {
            let config = self.live.config.write();
            let mut config = config.unwrap_or_else(PoisonError::into_inner);
            *config = Arc::new(self.config);
        }
        changes
    }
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

    /// Reads the file again and checks it. Nothing changes until it is
    /// committed.
    pub async fn begin(&self) -> Result<Pending<'_>, ReloadError> {
        let turn = self.turn.lock().await;
        let config = self.read().await?;
        // A changed one is never taken, so the one in use is still the one the
        // process started with.
        if config.listen != self.current().listen {
            return Err(ReloadError::Listen("listen"));
        }
        if config.metrics != self.current().metrics {
            return Err(ReloadError::Listen("metrics"));
        }
        Ok(Pending {
            live: self,
            config,
            _turn: turn,
        })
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

/// How the providers and the settings of `new` differ from those of `old`.
fn changes(old: &Config, new: &Config) -> Changes {
    // Without `..`, so that a new setting cannot be left out. `listen`,
    // `metrics` and `ui` are the caller's to compare.
    let Config {
        listen: _,
        metrics: _,
        ui: _,
        stop: old_stop,
        load: old_load,
        ledger: old_ledger,
        alerts: old_alerts,
        trusted_proxies: old_proxies,
        chatgpt: old_chatgpt,
        providers: old,
    } = old;
    let Config {
        listen: _,
        metrics: _,
        ui: _,
        stop: new_stop,
        load: new_load,
        ledger: new_ledger,
        alerts: new_alerts,
        trusted_proxies: new_proxies,
        chatgpt: new_chatgpt,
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
    let settings = [
        ("stop", old_stop != new_stop),
        ("load", old_load != new_load),
        ("ledger", old_ledger != new_ledger),
        ("alerts", old_alerts != new_alerts),
        ("trusted_proxies", old_proxies != new_proxies),
        ("chatgpt", old_chatgpt != new_chatgpt),
    ];
    Changes {
        added: missing_from(old, new),
        changed: changed.collect(),
        removed: missing_from(new, old),
        settings: listed(settings),
        ui: None,
        warnings: Vec::new(),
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
        allow_paths,
        test_path,
        disable_revoked,
        quota_path,
        emptiest_first,
        // No setting of the operator's.
        built_in: _,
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
        ("allow_paths", *allow_paths != new.allow_paths),
        ("test_path", *test_path != new.test_path),
        ("disable_revoked", *disable_revoked != new.disable_revoked),
        ("quota_path", *quota_path != new.quota_path),
        ("prefer", *emptiest_first != new.emptiest_first),
    ];
    listed(settings)
}

/// The names of the settings that differ, in the order they are given.
fn listed<const N: usize>(settings: [(&str, bool); N]) -> Vec<String> {
    let differs = settings.into_iter().filter(|(_, differs)| *differs);
    differs.map(|(name, _)| name.to_string()).collect()
}

/// What the routers are built with. `AppState` is taken from it for each
/// request, with the config that is current then.
#[derive(Clone)]
pub struct Gateway {
    /// Its `config` is replaced in every `AppState` taken from here.
    state: AppState,
    live: Arc<Live>,
    ui: Arc<UiPort>,
    stopping: Arc<Stopping>,
}

impl Gateway {
    /// With the UI's port closed and no stop begun.
    pub fn new(state: AppState, live: Arc<Live>) -> Gateway {
        Gateway {
            state,
            live,
            ui: Arc::default(),
            stopping: Arc::default(),
        }
    }

    pub fn ui(&self) -> &Arc<UiPort> {
        &self.ui
    }

    /// What the phases of a stop are read from and moved through.
    pub(crate) fn stopping(&self) -> &Arc<Stopping> {
        &self.stopping
    }

    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        self.state.clock.clone()
    }

    /// Reads the config file again and puts it in use, whole or not at all.
    pub async fn reload(&self) -> Result<Changes, ReloadError> {
        let pending = self.live.begin().await?;
        let wanted = pending.config().ui.clone();
        // All that can fail comes before the commit.
        let next = self.ui.prepare(&wanted).await;
        let next = next.map_err(|cause| ReloadError::Ui {
            listen: wanted.listen,
            cause,
        })?;
        let warning = pending.config().open_paths_warning();
        let mut changes = pending.commit();
        changes.warnings.extend(warning);
        changes.ui = self.ui.apply(next, self).await;
        Ok(changes)
    }
}

impl FromRef<Gateway> for AppState {
    fn from_ref(gateway: &Gateway) -> AppState {
        gateway.state.arriving(&gateway.live)
    }
}

impl AppState {
    /// For a request that arrives now.
    pub(crate) fn arriving(&self, live: &Arc<Live>) -> AppState {
        // Counted first: a secret written for a later config is then counted
        // after this, whatever happens in between.
        let written = self.pool.writes();
        AppState {
            config: live.current(),
            arrival: Arrival {
                written,
                live: Some(live.clone()),
            },
            ..self.clone()
        }
    }

    /// The config in use now, which may be a later one than this request's.
    pub(crate) fn config_now(&self) -> Arc<Config> {
        match &self.arrival.live {
            Some(live) => live.current(),
            None => self.config.clone(),
        }
    }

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

#[cfg(test)]
mod tests;
