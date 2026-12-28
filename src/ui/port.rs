//! The UI's port, which a reload opens, moves and closes while the gateway
//! runs. Each opening is served by a task of its own.

mod listen;

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::serve::Listener;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::config::UiConfig;
use crate::live::UiChange;
use crate::server::{self, Bounds, turned_true};
use crate::ui::sessions::Sessions;
use crate::{DRAIN_DEADLINE, Gateway};

/// Any user of the machine can connect here, and a connection takes one of the
/// descriptors that forwarding needs too.
const BOUNDS: Bounds = Bounds {
    port: "web UI",
    connections: 32,
    head: Duration::from_secs(10),
    unread: Duration::from_secs(60),
};

/// The open port, or why there is none.
#[derive(Default)]
pub struct UiPort {
    /// Held from `prepare` until what it prepared is in use, so that one
    /// change is decided on what the one before it left.
    turn: tokio::sync::Mutex<()>,
    /// Never held across a wait.
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    port: Port,
    /// Every opening that has not ended, those that only finish their
    /// connections too.
    tasks: JoinSet<()>,
    /// The gateway is stopping: nothing is opened any more.
    shut: bool,
}

#[derive(Default)]
enum Port {
    #[default]
    Off,
    /// The start could not open it.
    Failed {
        listen: SocketAddr,
        reason: String,
    },
    Open(Opening),
}

impl Port {
    fn state(&self) -> UiState {
        match self {
            Port::Off => UiState::Off,
            Port::Failed { listen, reason } => UiState::Failed {
                listen: *listen,
                reason: reason.clone(),
            },
            Port::Open(open) if open.is_listening() => UiState::Open {
                address: open.address,
            },
            Port::Open(open) => UiState::Failed {
                listen: open.listen,
                reason: "it stopped listening".to_string(),
            },
        }
    }
}

struct Opening {
    /// As configured, which may say port 0.
    listen: SocketAddr,
    /// As bound.
    address: SocketAddr,
    /// Its own: they end with it.
    sessions: Arc<Sessions>,
    stop: watch::Sender<bool>,
    /// Its sender lives as long as the listener does.
    listener: watch::Receiver<()>,
}

impl Opening {
    fn is_listening(&self) -> bool {
        self.listener.has_changed().is_ok()
    }

    /// Returns once the listener is closed. Its connections may run on.
    async fn close(mut self) {
        // First: connections still open may bring a request after this.
        self.sessions.end();
        // A send fails only when the task has ended.
        let _ = self.stop.send(true);
        // Nothing is ever sent, so this ends when the sender is dropped.
        let _ = self.listener.changed().await;
    }
}

/// However an opening goes, its sessions go with it.
impl Drop for Opening {
    fn drop(&mut self) {
        self.sessions.end();
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum UiState {
    Off,
    Failed { listen: SocketAddr, reason: String },
    Open { address: SocketAddr },
}

/// What `prepare` found to do. It keeps the turn until it is applied.
pub(crate) struct Next<'a> {
    change: Change,
    turn: tokio::sync::MutexGuard<'a, ()>,
}

enum Change {
    Keep,
    Close,
    Open {
        listener: TcpListener,
        listen: SocketAddr,
        address: SocketAddr,
    },
}

/// A listener that tells when it is closed.
struct Watched {
    // Declared first, so that the socket is closed when the sender goes.
    listener: TcpListener,
    _closed: watch::Sender<()>,
}

impl Listener for Watched {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (TcpStream, SocketAddr) {
        Listener::accept(&mut self.listener).await
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

impl UiPort {
    pub fn state(&self) -> UiState {
        self.inner().port.state()
    }

    /// A sign-in code for the port as it is open now, and its address. Both
    /// are taken under one look, so that no code is made for a port that has
    /// been replaced.
    pub(crate) fn new_code(&self) -> Result<(SocketAddr, String), UiState> {
        match &self.inner().port {
            Port::Open(open) if open.is_listening() => Ok((open.address, open.sessions.new_code())),
            port => Err(port.state()),
        }
    }

    /// Opens the port as a start does: a failure is kept and logged, and the
    /// gateway serves without the UI.
    pub(crate) async fn start(&self, wanted: &UiConfig, gateway: &Gateway) {
        match self.prepare(wanted).await {
            Ok(next) => {
                self.apply(next, gateway).await;
            }
            Err(error) => {
                self.inner().port = Port::Failed {
                    listen: wanted.listen,
                    reason: error.to_string(),
                };
            }
        }
        match self.state() {
            UiState::Off => {}
            UiState::Open { address } => tracing::info!(%address, "web UI open"),
            UiState::Failed { listen, reason } => tracing::error!(
                address = %listen,
                %reason,
                "cannot open the web UI; serving without it"
            ),
        }
    }

    /// Binds when `wanted` is on and not what is open now. Changes nothing yet.
    pub(crate) async fn prepare(&self, wanted: &UiConfig) -> io::Result<Next<'_>> {
        let turn = self.turn.lock().await;
        let (shut, open_for) = {
            let inner = self.inner();
            let open_for = match &inner.port {
                Port::Open(open) if open.is_listening() => Some(open.listen),
                _ => None,
            };
            (inner.shut, open_for)
        };
        let change = if shut || (wanted.enabled && open_for == Some(wanted.listen)) {
            Change::Keep
        } else if !wanted.enabled {
            Change::Close
        } else {
            let listener = listen::on(wanted.listen).await?;
            let address = listener.local_addr()?;
            Change::Open {
                listener,
                listen: wanted.listen,
                address,
            }
        };
        Ok(Next { change, turn })
    }

    /// Puts it in use. Returns once an old listener is closed.
    pub(crate) async fn apply(&self, next: Next<'_>, gateway: &Gateway) -> Option<UiChange> {
        // Kept to the end.
        let Next {
            change,
            turn: _turn,
        } = next;
        let (old, opened) = match change {
            Change::Keep => return None,
            Change::Close => (std::mem::take(&mut self.inner().port), false),
            Change::Open {
                listener,
                listen,
                address,
            } => {
                let sessions = Arc::new(Sessions::new(gateway.clock()));
                let app = super::app(gateway.clone(), sessions.clone());
                (self.open(listener, listen, address, sessions, app)?, true)
            }
        };
        let replaced = match old {
            Port::Open(old) if old.is_listening() => {
                old.close().await;
                true
            }
            _ => false,
        };
        match (replaced, opened) {
            (true, true) => Some(UiChange::Moved),
            (true, false) => Some(UiChange::Off),
            (false, true) => Some(UiChange::On),
            (false, false) => None,
        }
    }

    /// Serves `app` on `listener`, and returns what was there before. `None`,
    /// with the listener closed, when the gateway is stopping.
    fn open(
        &self,
        listener: TcpListener,
        listen: SocketAddr,
        address: SocketAddr,
        sessions: Arc<Sessions>,
        app: Router,
    ) -> Option<Port> {
        let mut inner = self.inner();
        if inner.shut {
            return None;
        }
        let (stop, stopped) = watch::channel(false);
        let (closed, listening) = watch::channel(());
        if address.ip().is_unspecified() {
            tracing::warn!(
                "the web UI listens beyond this machine; only let trusted networks reach it"
            );
        }
        let listener = Watched {
            listener,
            _closed: closed,
        };
        while inner.tasks.try_join_next().is_some() {}
        inner.tasks.spawn(serve(listener, app, stopped));
        let opening = Opening {
            listen,
            address,
            sessions,
            stop,
            listener: listening,
        };
        Some(std::mem::replace(&mut inner.port, Port::Open(opening)))
    }

    /// Closes the port for good and waits for its connections, which have
    /// `DRAIN_DEADLINE` to end. Dropping this ends them at once.
    pub(crate) async fn close(&self) {
        let mut tasks = self.take_all();
        while tasks.join_next().await.is_some() {}
    }

    /// Stops every opening and allows no further one. Dropping what is
    /// returned ends the connections that are left.
    fn take_all(&self) -> JoinSet<()> {
        let mut inner = self.inner();
        inner.shut = true;
        // Dropping the port's sender of `stop` stops it.
        inner.port = Port::Off;
        std::mem::take(&mut inner.tasks)
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        // Nothing that holds the lock can leave it half changed.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Ends the UI when dropped, so that nothing of it outlives the gateway. Its
/// tasks hold the gateway, and the gateway the port.
pub(crate) struct Closing(pub(crate) Arc<UiPort>);

impl Drop for Closing {
    fn drop(&mut self) {
        drop(self.0.take_all());
    }
}

/// One opening: until it is stopped, and then for as long as its connections
/// are given.
async fn serve<L: Listener>(listener: L, app: Router, stopped: watch::Receiver<bool>) {
    let (expire, expired) = watch::channel(false);
    let served = server::run(
        listener,
        move |_| app.clone(),
        stopped.clone(),
        expired,
        Some(BOUNDS),
    );
    let deadline = async move {
        turned_true(stopped).await;
        tokio::time::sleep(DRAIN_DEADLINE).await;
        // A send fails only when the server has already ended.
        let _ = expire.send(true);
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = served => {}
        () = deadline => {}
    }
}

#[cfg(test)]
mod tests;
