//! A gateway served on loopback, with its admin socket, from a temporary home
//! directory.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use torii::clock::ManualClock;
use torii::config::Config;
use torii::live::Live;
use torii::paths::Home;
use torii::pool::Pool;
use torii::proxy::Retries;
use torii::secret::MasterKey;
use torii::store::Store;
use torii::{AppState, Gateway, admin, build_app, http_client};

use super::{Link, TestDb};

pub struct TestGateway {
    pub base: String,
    pub store: Store,
    /// What `store` is opened on.
    pub db: TestDb,
    pub home: tempfile::TempDir,
    pub clock: Arc<ManualClock>,
    pub pool: Arc<Pool>,
    /// The router being served, for requests sent to it without a network.
    pub app: Router,
    /// What the routers are built with.
    pub gateway: Gateway,
    /// The config in use, as a reload replaces it.
    pub live: Arc<Live>,
    /// The original state, for driving refreshes independently of a request.
    pub state: AppState,
    providers_toml: String,
    server: JoinHandle<()>,
    operator: JoinHandle<()>,
}

impl TestGateway {
    pub async fn start(providers_toml: &str) -> Self {
        let home = tempfile::TempDir::new().unwrap();
        let db = TestDb::new(home.path()).await;
        let store = db.store().await;
        Self::serve(providers_toml, home, db, store).await
    }

    /// `start` with a store that reaches its server through a link, which the
    /// test can cut. `None` on SQLite, which has no server.
    pub async fn start_through_link(providers_toml: &str) -> Option<(Self, Link)> {
        let home = tempfile::TempDir::new().unwrap();
        let db = TestDb::new(home.path()).await;
        let (host, port) = db.server_address()?;
        let mut server = tokio::net::lookup_host((host, port)).await.unwrap();
        let link = Link::start(server.next().unwrap()).await;
        let target = db.target_through(link.address()).unwrap();
        let store = Store::connect(target).await.unwrap();
        Some((Self::serve(providers_toml, home, db, store).await, link))
    }

    /// `start` on SQLite whatever the other tests use, for a test that pauses
    /// the clock: a paused clock runs ahead while a socket is waited on, past
    /// the time a database call may take.
    pub async fn start_on_sqlite(providers_toml: &str) -> Self {
        let home = tempfile::TempDir::new().unwrap();
        let db = TestDb::sqlite(home.path());
        let store = db.store().await;
        Self::serve(providers_toml, home, db, store).await
    }

    /// Stops this gateway and starts a new one over the same home directory, so
    /// only what was stored survives.
    pub async fn restart(self) -> Self {
        // As a stop does: the bindings still being written are stored first.
        assert!(self.pool.settled(Duration::from_secs(10)).await);
        assert!(self.store.flush(Duration::from_secs(10)).await);
        self.server.abort();
        self.operator.abort();
        // Waited for, so the admin socket is free again.
        let _ = self.operator.await;
        let store = self.db.store().await;
        Self::serve(&self.providers_toml, self.home, self.db, store).await
    }

    /// A second gateway on the same database, in a home directory of its own:
    /// two instances of one deployment, with the master key they share.
    pub async fn second(&self, providers_toml: &str) -> Self {
        let home = tempfile::TempDir::new().unwrap();
        let key = self.home.path().join("master.key");
        std::fs::copy(&key, home.path().join("master.key")).unwrap();
        let db = self.db.same();
        let store = db.store().await;
        Self::serve(providers_toml, home, db, store).await
    }

    async fn serve(
        providers_toml: &str,
        home: tempfile::TempDir,
        db: TestDb,
        store: Store,
    ) -> Self {
        let paths = Home {
            dir: home.path().to_path_buf(),
        };
        let master = MasterKey::load_or_create(&paths.master_key()).unwrap();
        // As a start does, so that accounts can be added through the gateway.
        // One may be stored already: a restart takes it as it is.
        let check = master.seal(b"torii master key check");
        let check = store.keep_master_check(&check).await.unwrap();
        let start = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let clock = Arc::new(ManualClock::new(start));
        let pool = Arc::new(Pool::new(store.clone(), clock.clone()));
        // The file a reload reads.
        std::fs::write(paths.config(), providers_toml).unwrap();
        let config = Config::parse(providers_toml).unwrap();
        let live = Arc::new(Live::new(config, paths.config()));
        let state = AppState {
            config: live.current(),
            arrival: Default::default(),
            store: store.clone(),
            master: Arc::new(torii::sealer::Sealer::new(master, false)),
            master_check: Some(check.into()),
            clock: clock.clone(),
            pool: pool.clone(),
            http: http_client().unwrap(),
            slowdown: Arc::default(),
            // As many as a start gives, without the long waits.
            retries: Retries(Arc::new([Duration::from_millis(20); 2])),
            load: Arc::default(),
            refusals: Arc::default(),
            attempts: Arc::default(),
            requests: Arc::default(),
            alerts: Arc::default(),
            chatgpt: Arc::default(),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (admin_listener, socket) = admin::socket::bind(&paths.admin_sock()).unwrap();
        let gateway = Gateway::new(state.clone(), live.clone());
        let admin_app = admin::build_admin_app(gateway.clone());
        let operator = tokio::spawn(async move {
            let _socket = socket;
            axum::serve(admin_listener, admin_app).await.unwrap()
        });
        let app = build_app(gateway.clone());
        let service = app
            .clone()
            .into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        TestGateway {
            base,
            store,
            db,
            home,
            clock,
            pool,
            app,
            gateway,
            live,
            state,
            providers_toml: providers_toml.to_string(),
            server,
            operator,
        }
    }

    /// Creates a key that may use every provider and returns its plaintext.
    pub async fn key(&self, label: &str) -> String {
        self.store.create_key(label, None).await.unwrap().1
    }

    /// `key` for a key in a project, which may have a provider list of its own.
    pub async fn key_in(&self, project: &str, label: &str, providers: Option<&[&str]>) -> String {
        let providers: Option<Vec<String>> =
            providers.map(|list| list.iter().map(|name| name.to_string()).collect());
        let providers = providers.as_deref();
        let made = self.store.create_key_in(project, label, providers, &[]);
        made.await.unwrap().1
    }

    pub async fn account(&self, provider: &str, name: &str, secret: &str) {
        let path = self.home.path().join("master.key");
        let master = MasterKey::load_or_create(&path).unwrap();
        let sealed = master.seal(secret.as_bytes());
        self.db.add_account(provider, name, &sealed).await;
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
}
