//! torii: a pass-through gateway between our tools and LLM providers.

pub mod admin;
pub mod auth;
pub mod cli;
pub mod clock;
pub mod config;
pub mod limits;
pub mod paths;
pub mod pool;
pub mod proxy;
pub mod secret;
mod server;
pub mod store;
pub mod usage;
pub mod wire;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::extract::ConnectInfo;
use axum::routing::{any, get};
use axum::{Extension, Router};
use tokio::net::TcpListener;
use tokio::sync::watch;

use clock::{Clock, SystemClock};
use config::Config;
use paths::Home;
use pool::Pool;
use secret::MasterKey;
use store::{Store, StoreError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the requests in flight may take to finish after a shutdown. It is
/// well inside the `ExitTimeOut` of the launchd service.
const DRAIN_DEADLINE: Duration = Duration::from_secs(3);

/// What every request handler shares.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub store: Store,
    pub master: Arc<MasterKey>,
    pub clock: Arc<dyn Clock>,
    pub pool: Arc<Pool>,
    pub http: reqwest::Client,
    pub slowdown: Arc<proxy::Slowdown>,
}

impl AppState {
    /// Whether the master key opens the account's stored secret.
    pub(crate) fn secret_opens(&self, account_id: i64) -> Result<bool, StoreError> {
        let sealed = self.store.account_secret(account_id)?;
        Ok(self.master.open(&sealed).is_ok())
    }
}

/// The upstream client. It has no total timeout, because a reply may stream for
/// a long time, and never follows redirects, so a credential goes only to the
/// configured host. No decompression feature is compiled in.
pub fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        // Proxy variables in the environment must not redirect credentials.
        .no_proxy()
        .build()
}

pub fn build_app(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/p/{provider}/{*rest}", any(proxy::handle))
        .with_state(state)
}

/// Serves the gateway from `home` until `shutdown` resolves, then lets the
/// replies in flight finish, for a few seconds at most. Callers are served on
/// the configured address and the operator on the admin socket in `home`.
pub async fn serve(
    home: Home,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    serve_with(home, shutdown, std::future::pending()).await
}

/// `serve`, ending the wait for the replies in flight as soon as `hurry`
/// resolves. It is first polled after `shutdown` has resolved.
pub async fn serve_with(
    home: Home,
    shutdown: impl Future<Output = ()> + Send + 'static,
    hurry: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    home.ensure()?;
    if home.restrict()? {
        tracing::warn!("the home directory was open to group or others; set it to 0700");
    }
    let config = Config::load(&home.config())?;
    // Taken before the database is touched, so a second gateway stops here.
    let (admin_listener, _socket) = admin::socket::bind(&home.admin_sock())?;
    let store = Store::open(&home.db()).context("cannot open the database")?;
    let master = master_key(&home, &store)?;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let state = AppState {
        config: Arc::new(config),
        master: Arc::new(master),
        pool: Arc::new(Pool::new(store.clone(), clock.clone())),
        store,
        clock,
        http: http_client().context("cannot build the upstream client")?,
        slowdown: Arc::default(),
    };
    warn_of_unreadable(&state)?;
    let listen = state.config.listen;
    let listener = data_listener(&state.config, None)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    tracing::info!(%listen, "listening");
    let (stop, stopped) = watch::channel(false);
    let (expire, expired) = watch::channel(false);
    let data_app = build_app(state.clone());
    let data = server::run(
        listener,
        // The handler is told each caller's address, to slow down bad keys.
        move |peer: SocketAddr| data_app.clone().layer(Extension(ConnectInfo(peer))),
        stopped.clone(),
        expired.clone(),
    );
    let operator_app = admin::build_admin_app(state);
    let operator = server::run(
        admin_listener,
        move |_| operator_app.clone(),
        stopped,
        expired,
    );
    let signalled = async move {
        shutdown.await;
        // A send fails only when both servers have already ended.
        let _ = stop.send(true);
        tokio::select! {
            () = tokio::time::sleep(DRAIN_DEADLINE) => {}
            () = hurry => {}
        }
        let _ = expire.send(true);
        std::future::pending::<()>().await;
    };
    tokio::select! {
        _ = async { tokio::join!(data, operator) } => {}
        () = signalled => {}
    }
    Ok(())
}

/// The master key of `home`. A new one is made only while there are no accounts:
/// it could not open the secrets of those there are.
fn master_key(home: &Home, store: &Store) -> anyhow::Result<MasterKey> {
    let path = home.master_key();
    let present = path
        .try_exists()
        .with_context(|| format!("cannot look for {}", path.display()))?;
    if !present && !store.list_accounts(None)?.is_empty() {
        anyhow::bail!(
            "master key is missing but accounts exist; restore {} or remove the accounts",
            path.display()
        );
    }
    Ok(MasterKey::load_or_create(&path)?)
}

/// One line with the number of accounts whose secret the key does not open.
fn warn_of_unreadable(state: &AppState) -> Result<(), StoreError> {
    let mut count = 0;
    for account in state.store.list_accounts(None)? {
        count += usize::from(!state.secret_opens(account.id)?);
    }
    if count > 0 {
        tracing::warn!(count, "some stored secrets could not be opened");
    }
    Ok(())
}

/// The listener callers use, on the configured address. A `port` replaces the
/// configured one, so that a test can bind what `serve` would on a free port.
pub async fn data_listener(config: &Config, port: Option<u16>) -> std::io::Result<TcpListener> {
    let mut address = config.listen;
    if let Some(port) = port {
        address.set_port(port);
    }
    TcpListener::bind(address).await
}
