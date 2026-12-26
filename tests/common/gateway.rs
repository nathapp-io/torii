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
use torii::paths::Home;
use torii::pool::Pool;
use torii::secret::MasterKey;
use torii::store::Store;
use torii::{AppState, admin, build_app, http_client};

pub struct TestGateway {
    pub base: String,
    pub store: Store,
    pub home: tempfile::TempDir,
    pub clock: Arc<ManualClock>,
    pub pool: Arc<Pool>,
    /// The router being served, for requests sent to it without a network.
    pub app: Router,
    providers_toml: String,
    server: JoinHandle<()>,
    operator: JoinHandle<()>,
}

impl TestGateway {
    pub async fn start(providers_toml: &str) -> Self {
        Self::serve(providers_toml, tempfile::TempDir::new().unwrap()).await
    }

    /// Stops this gateway and starts a new one over the same home directory, so
    /// only what was stored survives.
    pub async fn restart(self) -> Self {
        self.server.abort();
        self.operator.abort();
        // Waited for, so the admin socket is free again.
        let _ = self.operator.await;
        Self::serve(&self.providers_toml, self.home).await
    }

    async fn serve(providers_toml: &str, home: tempfile::TempDir) -> Self {
        let paths = Home {
            dir: home.path().to_path_buf(),
        };
        let store = Store::open(&paths.db()).unwrap();
        let start = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let clock = Arc::new(ManualClock::new(start));
        let pool = Arc::new(Pool::new(store.clone(), clock.clone()));
        let state = AppState {
            config: Arc::new(Config::parse(providers_toml).unwrap()),
            store: store.clone(),
            master: Arc::new(MasterKey::load_or_create(&paths.master_key()).unwrap()),
            clock: clock.clone(),
            pool: pool.clone(),
            http: http_client().unwrap(),
            slowdown: Arc::default(),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (admin_listener, socket) = admin::socket::bind(&paths.admin_sock()).unwrap();
        let admin_app = admin::build_admin_app(state.clone());
        let operator = tokio::spawn(async move {
            let _socket = socket;
            axum::serve(admin_listener, admin_app).await.unwrap()
        });
        let app = build_app(state);
        let service = app
            .clone()
            .into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        TestGateway {
            base,
            store,
            home,
            clock,
            pool,
            app,
            providers_toml: providers_toml.to_string(),
            server,
            operator,
        }
    }

    /// Creates a key that may use every provider and returns its plaintext.
    pub fn key(&self, label: &str) -> String {
        self.store.create_key(label, None).unwrap().1
    }

    pub fn account(&self, provider: &str, name: &str, secret: &str) {
        let path = self.home.path().join("master.key");
        let master = MasterKey::load_or_create(&path).unwrap();
        self.store
            .add_account(provider, name, &master.seal(secret.as_bytes()))
            .unwrap();
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
}
