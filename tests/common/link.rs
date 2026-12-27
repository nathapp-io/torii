//! A forwarder on loopback between a test and a server, which can be cut or
//! frozen as a network path can.
#![allow(dead_code)] // each test binary uses its own part

use std::net::SocketAddr;

use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Pass,
    Freeze,
    Cut,
}

#[derive(Clone, Copy)]
struct State {
    mode: Mode,
    /// How often the link was frozen and cut, so that a connection learns of
    /// it even when the link has been restored since.
    freezes: u64,
    cuts: u64,
}

pub struct Link {
    address: SocketAddr,
    state: watch::Sender<State>,
}

impl Link {
    pub async fn start(target: SocketAddr) -> Link {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let state = watch::Sender::new(State {
            mode: Mode::Pass,
            freezes: 0,
            cuts: 0,
        });
        let seen = state.subscribe();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(forward(client, target, seen.clone()));
            }
        });
        Link { address, state }
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Closes every connection, and each new one until `restore`.
    pub fn cut(&self) {
        self.state.send_modify(|state| {
            state.mode = Mode::Cut;
            state.cuts += 1;
        });
    }

    /// Stops passing bytes and closes nothing. A connection that was frozen
    /// stays so; one made before `restore` is frozen too.
    pub fn freeze(&self) {
        self.state.send_modify(|state| {
            state.mode = Mode::Freeze;
            state.freezes += 1;
        });
    }

    /// Lets new connections through again.
    pub fn restore(&self) {
        self.state.send_modify(|state| state.mode = Mode::Pass);
    }
}

async fn forward(mut client: TcpStream, target: SocketAddr, mut state: watch::Receiver<State>) {
    let born = *state.borrow_and_update();
    if born.mode == Mode::Cut {
        return;
    }
    let Ok(mut server) = TcpStream::connect(target).await else {
        return;
    };
    if born.mode == Mode::Pass {
        tokio::select! {
            // First, so that nothing is passed once the link is disturbed.
            biased;
            _ = state.wait_for(|s| (s.freezes, s.cuts) != (born.freezes, born.cuts)) => {}
            _ = copy_bidirectional(&mut client, &mut server) => return,
        }
    }
    // Frozen: both sockets stay open until the link is cut or dropped.
    let _ = state.wait_for(|state| state.cuts != born.cuts).await;
}
