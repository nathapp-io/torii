//! torii: a pass-through gateway between our tools and LLM providers.

pub mod admin;
pub mod alerts;
mod amounts;
pub mod attempts;
mod attention;
pub mod auth;
pub mod backup;
pub(crate) mod calendar;
pub mod chatgpt;
pub mod cli;
pub mod clock;
pub mod config;
pub mod core_dumps;
mod cost;
mod hourly;
mod jobs;
pub mod limits;
pub mod live;
pub mod log_file;
mod master;
pub mod metrics;
mod numbers;
pub mod paths;
pub mod pool;
pub mod proxy;
mod publish;
pub mod quota;
pub mod refusals;
pub mod reset;
pub mod retention;
mod revoked;
pub mod rotate;
pub mod sealer;
pub mod secret;
mod server;
mod setup;
mod shared;
mod stopping;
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
#[cfg(test)]
#[path = "../tests/common/upstream.rs"]
#[allow(dead_code)]
mod testupstream;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::extract::ConnectInfo;
use axum::routing::{any, get};
use axum::{Extension, Router};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing_subscriber::filter::{LevelFilter, Targets};

use clock::{Clock, SystemClock};
use config::{Config, StopConfig};
use jobs::keep_doing;
pub use live::Gateway;
use live::Live;
use paths::Home;
use pool::{Pool, SETTLE_WAIT};
use sealer::Sealer;
use server::turned_true;
pub use setup::{Setup, SetupError, log_file as log_file_named};
use store::{Account, PgTarget, Store, StoreError};

/// The release, and the commit of the build where it is known.
pub const VERSION: &str = env!("TORII_VERSION");

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Finished connections kept to each provider for the next requests. Each takes
/// a descriptor, and after a burst there would be one for every request.
const KEPT_PER_HOST: usize = 16;
/// How long the web UI's connections may take to finish after the gateway
/// stops. The gateway's own waits are those of `[stop]` in the config.
const DRAIN_DEADLINE: Duration = Duration::from_secs(3);
/// How long storing the last usage rows may take after that, also well inside
/// the `ExitTimeOut`. A refresh that has asked the issuer gets as long.
const FLUSH_DEADLINE: Duration = Duration::from_secs(5);
/// After what time the last counts are tried to be stored again.
const AGAIN_IN: Duration = Duration::from_millis(50);

/// What every request handler shares.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub arrival: live::Arrival,
    pub store: Store,
    pub master: Arc<Sealer>,
    /// The database's check value as `master` opened it at start; `None` when
    /// there was none. A secret is stored only while it is still the same.
    pub master_check: Option<Arc<[u8]>>,
    pub clock: Arc<dyn Clock>,
    pub pool: Arc<Pool>,
    pub http: reqwest::Client,
    pub slowdown: Arc<proxy::Slowdown>,
    /// The waits before a request is sent to the same account again.
    pub retries: proxy::Retries,
    /// What the requests under way take.
    pub load: Arc<proxy::Load>,
    pub refusals: Arc<refusals::Refusals>,
    /// What came of the requests sent to each account.
    pub attempts: Arc<attempts::Attempts>,
    /// The requests that have ended since the start.
    pub requests: Arc<metrics::Requests>,
    pub alerts: Arc<alerts::Turn>,
    /// What this instance remembers about ChatGPT sign-ins.
    pub chatgpt: Arc<chatgpt::logins::ChatGptState>,
}

impl AppState {
    /// Whether the master key opens the account's stored secret; `None` when
    /// the account has none.
    pub(crate) async fn secret_opens(&self, account: &Account) -> Result<Option<bool>, StoreError> {
        let sealed = self.store.account_secret(account.id).await?;
        Ok((!sealed.is_empty()).then(|| self.master.open(account, &sealed).is_ok()))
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
        .pool_max_idle_per_host(KEPT_PER_HOST)
        // Proxy variables in the environment must not redirect credentials.
        .no_proxy()
        .build()
}

pub fn build_app(gateway: Gateway) -> Router {
    let close =
        axum::middleware::from_fn_with_state(gateway.clone(), stopping::close_after_leaving);
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(stopping::readyz))
        .route("/p/{provider}/{*rest}", any(proxy::handle))
        .layer(close)
        .with_state(gateway)
}

/// Serves the gateway from `setup` until `shutdown` resolves, then runs the
/// phases of the stop the config asks for. Callers are served on the configured
/// address and the operator on the admin socket in the home.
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
        config_file,
    } = setup;
    home.ensure()?;
    if home.restrict()? {
        tracing::warn!("the home directory was open to group or others; set it to 0700");
    }
    // Named by TORII_CONFIG_FILE when it says, so that the file can be
    // mounted elsewhere; a reload reads this same one.
    let config_path = config_file.unwrap_or_else(|| home.config());
    let config = Config::load(&config_path)?;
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
        started = start(&home, config, &config_path, database, master_key_file) => started?,
    };
    // The bound address, which names the port when the config says 0.
    let listen = listener.local_addr().unwrap_or(state.config.listen);
    let config = state.config.clone();
    let (stop, stopped) = watch::channel(false);
    let (expire, expired) = watch::channel(false);
    let (rush, rushed) = watch::channel(false);
    let store = state.store.clone();
    let pool = state.pool.clone();
    let chatgpt = state.chatgpt.clone();
    let (refusals, attempts) = (state.refusals.clone(), state.attempts.clone());
    let clock = state.clock.clone();
    // Ends with this future.
    let _jobs = start_jobs(&state, &live);
    let gateway = Gateway::new(state, live.clone());
    let stopping = gateway.stopping().clone();
    let ui = gateway.ui().clone();
    // Also when this future is dropped.
    let closing = ui::Closing(ui.clone());
    ui.start(&config.ui, &gateway).await;
    let metrics = metrics::open(config.metrics).await;
    if let Some(warning) = config.open_paths_warning() {
        tracing::warn!("{warning}");
    }
    tracing::info!(%listen, database, version = VERSION, "listening");
    let data_app = build_app(gateway.clone());
    let data = server::run(
        listener,
        // The handler is told each caller's address, to slow down bad keys.
        move |peer: SocketAddr| data_app.clone().layer(Extension(ConnectInfo(peer))),
        stopped.clone(),
        expired.clone(),
        // Whoever can reach the port can fill it, without a key.
        Some(server::for_callers(server::descriptor_limit())),
    );
    let page_stopped = stopped.clone();
    let page = async move {
        turned_true(page_stopped).await;
        // The UI gives its connections a time of its own, which only a second
        // signal cuts short.
        tokio::select! {
            () = ui.close() => {}
            () = turned_true(rushed) => {}
        }
    };
    let metrics = metrics::serve(metrics, gateway.clone(), stopped.clone(), expired.clone());
    let operator_app = admin::build_admin_app(gateway);
    let operator = server::run(
        admin_listener,
        move |_| operator_app.clone(),
        stopped,
        expired,
        // Only the operator can open its socket.
        None,
    );
    let refreshes = chatgpt.clone();
    let signalled = async move {
        shutdown.await;
        refreshes.refreshes.stop();
        // Both waits are the ones in the config in use when the signal came.
        let StopConfig { wait, finish } = live.current().stop;
        stopping.leave();
        let mut hurry = std::pin::pin!(hurry);
        // A second signal drops what is left at once.
        let hurried = tokio::select! {
            () = tokio::time::sleep(wait) => false,
            () = &mut hurry => true,
        };
        // Finishing: no more connections, and in-flight replies go on.
        stopping.finish();
        let _ = stop.send(true);
        let hurried = hurried
            || tokio::select! {
                () = tokio::time::sleep(finish) => false,
                () = &mut hurry => true,
            };
        let _ = expire.send(true);
        // The UI may still be ending its connections.
        if !hurried {
            hurry.await;
        }
        let _ = rush.send(true);
        std::future::pending::<()>().await;
    };
    tokio::select! {
        _ = async { tokio::join!(data, operator, page, metrics) } => {}
        () = signalled => {}
    }
    drop(closing);
    // Every request has ended, so its row has been taken. The last binding
    // before the process ends is stored first, as a stop may come before its
    // write has ended.
    // A used refresh token is lost unless its successor is stored: a refresh
    // that asked is waited for beside the flush, and none asks from now on.
    chatgpt.refreshes.stop();
    let flushed = async {
        pool.settled(SETTLE_WAIT).await;
        let now = clock.now();
        let counted = async {
            // Neither waits for the lock of another program, so again and again.
            while refusals.store(&store, now).await.is_err()
                || attempts.store(&store, now).await.is_err()
            {
                tokio::time::sleep(AGAIN_IN).await;
            }
        };
        let counted = tokio::time::timeout(FLUSH_DEADLINE, counted);
        let (flushed, counted) = tokio::join!(store.flush(FLUSH_DEADLINE), counted);
        if counted.is_err() {
            tracing::error!(
                "stopping before the last counts of refused requests and attempts were stored"
            );
        }
        flushed
    };
    let (refreshed, flushed) = tokio::join!(chatgpt.refreshes.settled(FLUSH_DEADLINE), flushed);
    if !flushed {
        let lost = store.unstored_rows();
        tracing::error!(lost, "stopping before all usage rows were stored");
    }
    if !refreshed {
        tracing::error!("stopping before the refresh of a sign-in had ended");
    }
    Ok(())
}

/// What goes on in the background until the set is dropped.
fn start_jobs(state: &AppState, live: &Arc<Live>) -> JoinSet<()> {
    let mut jobs = JoinSet::new();
    let of = state.clone();
    jobs.spawn(keep_doing(
        "storing the counts of refused requests",
        move || refusals::keep_storing(of.clone()),
    ));
    let of = state.clone();
    jobs.spawn(keep_doing("storing the counts of attempts", move || {
        attempts::keep_storing(of.clone())
    }));
    let (of, config) = (state.clone(), live.clone());
    jobs.spawn(keep_doing("deleting old usage", move || {
        retention::keep_pruning(of.clone(), config.clone())
    }));
    let (of, config) = (state.clone(), live.clone());
    jobs.spawn(keep_doing("alerts", move || {
        alerts::keep_looking(of.clone(), config.clone())
    }));
    let (of, config) = (state.clone(), live.clone());
    jobs.spawn(keep_doing("asking for quotas", move || {
        quota::keep_asking(of.clone(), config.clone())
    }));
    jobs
}

/// The steps of a start that may have to wait: the database, the master key and
/// the listener. Returns also the config in use and the kind of database.
async fn start(
    home: &Home,
    config: Config,
    config_path: &Path,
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
    let live = Arc::new(Live::new(config, config_path.to_path_buf()));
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
        retries: Default::default(),
        load: Arc::default(),
        refusals: Arc::default(),
        attempts: Arc::default(),
        requests: Arc::default(),
        alerts: Arc::default(),
        chatgpt: Arc::default(),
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use futures_util::future::join_all;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tracing::Level;

    /// Each connection kept takes a descriptor that callers may need.
    #[tokio::test]
    async fn a_burst_leaves_few_connections_to_a_provider() {
        const BURST: usize = 40;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let open = Arc::new(AtomicUsize::new(0));
        let all_here = Arc::new(tokio::sync::Barrier::new(BURST));
        let counted = open.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (open, all_here) = (counted.clone(), all_here.clone());
                tokio::spawn(async move {
                    open.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.read(&mut [0; 4096]).await;
                    all_here.wait().await;
                    let reply = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";
                    stream.write_all(reply).await.unwrap();
                    // Ends when the client closes it.
                    let _ = stream.read(&mut [0; 1]).await;
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        let client = super::http_client().unwrap();
        for reply in join_all((0..BURST).map(|_| client.get(&url).send())).await {
            assert_eq!(reply.unwrap().status(), 200);
        }

        let settled = tokio::time::timeout(Duration::from_secs(10), async {
            while open.load(Ordering::SeqCst) > super::KEPT_PER_HOST {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        assert!(
            settled.await.is_ok(),
            "{} stay open",
            open.load(Ordering::SeqCst)
        );
        // They are kept for the next requests, not closed one and all.
        assert!(open.load(Ordering::SeqCst) > 0);
    }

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
