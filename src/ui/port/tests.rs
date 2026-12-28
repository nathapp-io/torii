use std::time::Duration;

use axum::routing::get;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::*;
use crate::clock::SystemClock;

fn sessions() -> Arc<Sessions> {
    Arc::new(Sessions::new(Arc::new(SystemClock)))
}

async fn open(port: &UiPort) -> (UiConfig, SocketAddr) {
    let wanted = UiConfig {
        enabled: true,
        listen: "127.0.0.1:0".parse().unwrap(),
        allow_non_loopback: false,
    };
    let listener = TcpListener::bind(wanted.listen).await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new();
    port.open(listener, wanted.listen, address, sessions(), app);
    (wanted, address)
}

/// Nothing is known to end an opening, and if something did, the port must not
/// be taken for open.
#[tokio::test]
async fn an_opening_that_ended_is_not_open_and_is_opened_anew() {
    let port = UiPort::default();
    let (wanted, address) = open(&port).await;
    assert_eq!(port.state(), UiState::Open { address });

    port.inner().tasks.abort_all();
    // The task ends, and drops its listener, when the runtime gets to it.
    while matches!(port.state(), UiState::Open { .. }) {
        tokio::task::yield_now().await;
    }

    let expected = UiState::Failed {
        listen: wanted.listen,
        reason: "it stopped listening".to_string(),
    };
    assert_eq!(port.state(), expected);
    let next = port.prepare(&wanted).await.unwrap();
    assert!(matches!(next.change, Change::Open { .. }));
}

fn on_every_address(listen: &str) -> UiConfig {
    UiConfig {
        enabled: true,
        listen: listen.parse().unwrap(),
        allow_non_loopback: true,
    }
}

/// `torii ui` prints a link to 127.0.0.1 for a port on every address, so a
/// program that is already reached there would be handed the code. Linux
/// refuses these by itself; macOS would let both have the port.
#[tokio::test]
async fn a_port_another_program_is_reached_on_is_not_opened_on_every_address() {
    for (theirs, ours) in [
        ("127.0.0.1", "0.0.0.0"),
        ("127.0.0.1", "[::]"),
        ("0.0.0.0", "0.0.0.0"),
        ("0.0.0.0", "[::]"),
    ] {
        let other = TcpListener::bind((theirs, 0)).await.unwrap();
        let taken = other.local_addr().unwrap().port();
        let port = UiPort::default();

        let wanted = on_every_address(&format!("{ours}:{taken}"));
        let refused = port.prepare(&wanted).await.err().map(|error| error.kind());

        let expected = Some(io::ErrorKind::AddrInUse);
        assert_eq!(refused, expected, "{ours} beside {theirs}");
    }
}

/// Where the system already takes IPv4 on `[::]` by default, as most do, this
/// holds without torii asking for it too.
#[tokio::test]
async fn a_port_on_every_ipv6_address_is_reached_on_127_0_0_1() {
    let port = UiPort::default();
    let next = port.prepare(&on_every_address("[::]:0")).await.unwrap();
    let Change::Open {
        listener, address, ..
    } = &next.change
    else {
        panic!("nothing was opened");
    };

    assert!(!socket2::SockRef::from(listener).only_v6().unwrap());
    let there = TcpStream::connect(("127.0.0.1", address.port()));
    let (there, accepted) = tokio::join!(there, listener.accept());
    assert_eq!(
        there.unwrap().local_addr().unwrap().port(),
        accepted.unwrap().1.port()
    );
}

#[tokio::test]
async fn nothing_is_opened_after_a_close() {
    let port = UiPort::default();
    let (wanted, _) = open(&port).await;

    port.close().await;

    assert_eq!(port.state(), UiState::Off);
    let next = port.prepare(&wanted).await.unwrap();
    assert!(matches!(next.change, Change::Keep));
    drop(next);
    let listener = TcpListener::bind(wanted.listen).await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new();
    let opened = port.open(listener, wanted.listen, address, sessions(), app);
    assert!(opened.is_none());
    assert_eq!(port.state(), UiState::Off);
}

/// Connections in memory, so that the clock can stand still while the UI's
/// port serves them.
struct Piped(mpsc::UnboundedReceiver<DuplexStream>);

impl Listener for Piped {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (DuplexStream, ()) {
        match self.0.recv().await {
            Some(io) => (io, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

struct PipedPort {
    connect: mpsc::UnboundedSender<DuplexStream>,
    stop: watch::Sender<bool>,
    served: JoinHandle<()>,
}

impl PipedPort {
    /// One opening as the port serves it.
    fn open() -> PipedPort {
        let (connect, incoming) = mpsc::unbounded_channel();
        let (stop, stopped) = watch::channel(false);
        let app = Router::new().route("/", get(|| async { "here" }));
        let served = tokio::spawn(serve(Piped(incoming), app, stopped));
        PipedPort {
            connect,
            stop,
            served,
        }
    }

    async fn send(&self, sent: &str) -> DuplexStream {
        let (mut near, far) = tokio::io::duplex(4096);
        self.connect.send(far).unwrap();
        near.write_all(sent.as_bytes()).await.unwrap();
        near
    }
}

const GET: &str = "GET / HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n";

/// What arrives until the other end closes, and how long that took.
async fn until_closed(mut stream: DuplexStream) -> (String, Duration) {
    let asked = Instant::now();
    let mut reply = Vec::new();
    let read = stream.read_to_end(&mut reply);
    let ended = tokio::time::timeout(Duration::from_secs(600), read).await;
    ended.expect("the connection stays open").unwrap();
    (String::from_utf8(reply).unwrap(), asked.elapsed())
}

fn about_ten_seconds(took: Duration) {
    let expected = Duration::from_secs(10)..Duration::from_secs(11);
    assert!(expected.contains(&took), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn headers_that_do_not_arrive_end_the_connection() {
    let port = PipedPort::open();
    for sent in ["", "GET / HTTP/1.1\r\nhost: 127."] {
        let (reply, took) = until_closed(port.send(sent).await).await;

        assert_eq!(reply, "", "{sent:?}");
        about_ten_seconds(took);
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_kept_alive_and_idle_ends_too() {
    let port = PipedPort::open();

    let (reply, took) = until_closed(port.send(GET).await).await;

    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert!(reply.ends_with("here"), "{reply}");
    about_ten_seconds(took);
}

#[tokio::test(start_paused = true)]
async fn only_so_many_connections_are_served_at_once() {
    let port = PipedPort::open();
    let started = Instant::now();
    let mut held = Vec::new();
    for _ in 0..31 {
        held.push(port.send("").await);
    }

    let mut last = port.send(GET).await;
    let mut reply = [0; 12];
    last.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply, b"HTTP/1.1 200");
    assert!(started.elapsed() < Duration::from_secs(1));
    held.push(last);

    // It waits until one of them ends, here by sending no request in time.
    let (reply, _) = until_closed(port.send(GET).await).await;
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert!(started.elapsed() >= Duration::from_secs(10));
}

#[tokio::test(start_paused = true)]
async fn a_stop_does_not_wait_for_a_connection_to_end() {
    let port = PipedPort::open();
    let mut held = Vec::new();
    for _ in 0..32 {
        let mut stream = port.send(GET).await;
        stream.read_exact(&mut [0; 12]).await.unwrap();
        held.push(stream);
    }
    let _waiting = port.send(GET).await;
    let stopping = Instant::now();

    port.stop.send(true).unwrap();
    port.served.await.unwrap();

    assert!(stopping.elapsed() < Duration::from_secs(1));
}
