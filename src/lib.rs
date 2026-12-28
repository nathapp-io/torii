//! torii: a pass-through gateway between our tools and LLM providers.

pub mod admin;
pub mod auth;
pub mod cli;
pub mod clock;
pub mod config;
mod cost;
pub mod limits;
pub mod live;
mod master;
pub mod paths;
pub mod pool;
pub mod proxy;
mod publish;
pub mod reset;
pub mod secret;
mod server;
mod setup;
pub mod store;
pub mod ui;
pub mod usage;
pub mod wire;

// The tests in the library use the same test database as those outside it.
#[cfg(test)]
extern crate self as torii;
#[cfg(test)]
#[path = "../tests/common/db.rs"]
mod testdb;
#[cfg(test)]
#[path = "../tests/common/link.rs"]
mod testlink;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::extract::ConnectInfo;
use axum::routing::{any, get};
use axum::{Extension, Router};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing_subscriber::filter::{LevelFilter, Targets};

use clock::{Clock, SystemClock};
use config::Config;
pub use live::Gateway;
use live::Live;
use paths::Home;
use pool::Pool;
use secret::MasterKey;
use server::turned_true;
pub use setup::{Setup, SetupError};
use store::{PgTarget, Store, StoreError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the requests in flight may take to finish after a shutdown. It is
/// well inside the `ExitTimeOut` of the launchd service.
const DRAIN_DEADLINE: Duration = Duration::from_secs(3);
/// How long storing the last usage rows may take after that, also well inside
/// the `ExitTimeOut`.
const FLUSH_DEADLINE: Duration = Duration::from_secs(5);

/// What every request handler shares.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub arrival: live::Arrival,
    pub store: Store,
    pub master: Arc<MasterKey>,
    /// The database's check value as `master` opened it at start; `None` when
    /// there was none. A secret is stored only while it is still the same.
    pub master_check: Option<Arc<[u8]>>,
    pub clock: Arc<dyn Clock>,
    pub pool: Arc<Pool>,
    pub http: reqwest::Client,
    pub slowdown: Arc<proxy::Slowdown>,
}

impl AppState {
    /// Whether the master key opens the account's stored secret; `None` when
    /// the account has none.
    pub(crate) async fn secret_opens(&self, account_id: i64) -> Result<Option<bool>, StoreError> {
        let sealed = self.store.account_secret(account_id).await?;
        Ok((!sealed.is_empty()).then(|| self.master.open(&sealed).is_ok()))
    }
}

/// What the gateway's log holds. sqlx's own lines are left out: a warning or
/// a notice it passes on can name the database, the user or a host, and the
/// store says itself what failed.
pub fn log_filter() -> Targets {
    Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target("sqlx", LevelFilter::OFF)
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

pub fn build_app(gateway: Gateway) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/p/{provider}/{*rest}", any(proxy::handle))
        .with_state(gateway)
}

/// Serves the gateway from `setup` until `shutdown` resolves, then lets the
/// replies in flight finish, for a few seconds at most. Callers are served on
/// the configured address and the operator on the admin socket in the home.
pub async fn serve(
    setup: Setup,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let never = std::future::pending;
    serve_with(setup, never(), shutdown, never()).await
}

/// `serve`, with two more things to wait for. If `abandon` resolves before the
/// gateway listens, the start is given up where it stands and nothing is served.
/// `hurry` ends the wait for the replies in flight; it is first polled after
/// `shutdown`, which is first polled once the gateway listens.
pub async fn serve_with(
    setup: Setup,
    abandon: impl Future<Output = ()>,
    shutdown: impl Future<Output = ()> + Send + 'static,
    hurry: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let Setup {
        home,
        database,
        master_key_file,
    } = setup;
    home.ensure()?;
    if home.restrict()? {
        tracing::warn!("the home directory was open to group or others; set it to 0700");
    }
    let config = Config::load(&home.config())?;
    // Taken before the database is touched, so a second gateway stops here.
    let (admin_listener, _socket) = admin::socket::bind(&home.admin_sock())?;
    // Under the lock just taken, as they are written under it.
    publish::remove_leftovers(&home);
    // Every step of the start may be dropped: a database step is one statement
    // or one transaction, and a key file is made without waiting.
    let (state, live, listener, database) = tokio::select! {
        // First, so that a stop asked for is not put off by a step that is ready.
        biased;
        () = abandon => {
            tracing::info!("stopped before listening");
            return Ok(());
        }
        started = start(&home, config, database, master_key_file) => started?,
    };
    // The bound address, which names the port when the config says 0.
    let listen = listener.local_addr().unwrap_or(state.config.listen);
    let config = state.config.clone();
    let (stop, stopped) = watch::channel(false);
    let (expire, expired) = watch::channel(false);
    let store = state.store.clone();
    let gateway = Gateway::new(state, live);
    let ui = gateway.ui().clone();
    // Also when this future is dropped.
    let closing = ui::Closing(ui.clone());
    ui.start(&config.ui, &gateway).await;
    tracing::info!(%listen, database, "listening");
    let data_app = build_app(gateway.clone());
    let data = server::run(
        listener,
        // The handler is told each caller's address, to slow down bad keys.
        move |peer: SocketAddr| data_app.clone().layer(Extension(ConnectInfo(peer))),
        stopped.clone(),
        expired.clone(),
        None,
    );
    let page_stopped = stopped.clone();
    let page_expired = expired.clone();
    let page = async move {
        turned_true(page_stopped).await;
        tokio::select! {
            () = ui.close() => {}
            () = turned_true(page_expired) => {}
        }
    };
    let operator_app = admin::build_admin_app(gateway);
    let operator = server::run(
        admin_listener,
        move |_| operator_app.clone(),
        stopped,
        expired,
        None,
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
        _ = async { tokio::join!(data, operator, page) } => {}
        () = signalled => {}
    }
    drop(closing);
    // Every request has ended, so its row has been taken.
    if !store.flush(FLUSH_DEADLINE).await {
        let lost = store.unstored_rows();
        tracing::error!(lost, "stopping before all usage rows were stored");
    }
    Ok(())
}

/// The steps of a start that may have to wait: the database, the master key and
/// the listener. Returns also the config in use and the kind of database.
async fn start(
    home: &Home,
    config: Config,
    database: Option<PgTarget>,
    master_key_file: Option<PathBuf>,
) -> anyhow::Result<(AppState, Arc<Live>, TcpListener, &'static str)> {
    let shared = database.is_some();
    let (database, store) = match database {
        Some(target) => ("postgresql", Store::connect(target).await),
        None => ("sqlite", Store::open(&home.db()).await),
    };
    let store = store.context("cannot open the database")?;
    // Before the listener opens, so a refused instance answers no request.
    let master = master::at_start(home, master_key_file, &store, shared).await?;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let live = Arc::new(Live::new(config, home.config()));
    let state = AppState {
        config: live.current(),
        arrival: Default::default(),
        master: Arc::new(master.key),
        master_check: master.check.map(Arc::from),
        pool: Arc::new(Pool::new(store.clone(), clock.clone())),
        store,
        clock,
        http: http_client().context("cannot build the upstream client")?,
        slowdown: Arc::default(),
    };
    let listen = state.config.listen;
    let listener = data_listener(&state.config, None)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    Ok((state, live, listener, database))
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

#[cfg(test)]
mod tests {
    use tracing::Level;

    #[test]
    fn the_log_takes_nothing_from_sqlx() {
        let filter = super::log_filter();

        for target in [
            "sqlx::postgres::notice",
            "sqlx_core::pool::inner",
            "sqlx_core::pool::connection",
            "sqlx_postgres::options::parse",
        ] {
            assert!(!filter.would_enable(target, &Level::ERROR), "{target}");
        }
        assert!(filter.would_enable("torii::store::queue", &Level::INFO));
        assert!(!filter.would_enable("torii::store::queue", &Level::DEBUG));
    }
}
