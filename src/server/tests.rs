use std::net::SocketAddr;

use axum::routing::{get, post};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

/// Far longer than a test takes.
const NEVER: Duration = Duration::from_secs(600);
/// For what must happen, however slow the machine is.
const PATIENCE: Duration = Duration::from_secs(30);

/// A port with `connections` slots. Its `/slow` takes twice `head`, and its
/// `/big` is more than the system holds for a caller that does not read.
async fn port(
    connections: usize,
    head: Duration,
    unread: Duration,
) -> (SocketAddr, watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let slow = move || async move {
        tokio::time::sleep(head * 2).await;
        "done"
    };
    let app = Router::new()
        .route("/slow", get(slow))
        .route("/big", get(|| async { vec![b'x'; 32 << 20] }))
        .route("/upload", post(|_: axum::body::Bytes| async { "done" }))
        .route("/", get(|| async { "done" }));
    let (stop, stopped) = watch::channel(false);
    let bounds = Bounds {
        port: "test",
        connections,
        head,
        unread,
    };
    let expired = stopped.clone();
    tokio::spawn(run(
        listener,
        move |_| app.clone(),
        stopped,
        expired,
        Some(bounds),
    ));
    (address, stop)
}

async fn send(stream: &mut TcpStream, path: &str) {
    let request = format!("GET {path} HTTP/1.1\r\nhost: localhost\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
}

async fn reply(stream: &mut TcpStream) {
    let mut said = Vec::new();
    let mut part = [0; 1024];
    while !said.ends_with(b"done") {
        let read = stream.read(&mut part).await.unwrap();
        assert_ne!(read, 0, "closed after {said:?}");
        said.extend_from_slice(&part[..read]);
    }
}

async fn ask(stream: &mut TcpStream, path: &str) {
    send(stream, path).await;
    reply(stream).await;
}

/// Whether a new caller is served.
async fn serves(address: SocketAddr, within: Duration) -> bool {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let asked = tokio::time::timeout(within, ask(&mut stream, "/"));
    asked.await.is_ok()
}

#[tokio::test]
async fn an_idle_connection_ends() {
    let (address, _stop) = port(8, Duration::from_millis(300), NEVER).await;
    let mut silent = TcpStream::connect(address).await.unwrap();
    let mut used = TcpStream::connect(address).await.unwrap();
    send(&mut used, "/").await;
    reply(&mut used).await;

    for idle in [&mut silent, &mut used] {
        let ended = tokio::time::timeout(PATIENCE, idle.read(&mut [0; 1024])).await;
        assert!(matches!(ended, Ok(Ok(0) | Err(_))), "{ended:?}");
    }
}

#[tokio::test]
async fn a_slow_reply_and_a_slow_upload_are_not_idle() {
    let head = Duration::from_secs(1);
    let (address, _stop) = port(8, head, NEVER).await;
    let mut slow = TcpStream::connect(address).await.unwrap();
    let mut upload = TcpStream::connect(address).await.unwrap();
    let start = b"POST /upload HTTP/1.1\r\nhost: localhost\r\ncontent-length: 2\r\n\r\na";
    upload.write_all(start).await.unwrap();

    ask(&mut slow, "/slow").await;
    // By now the upload has taken longer than an idle connection may.
    upload.write_all(b"b").await.unwrap();
    reply(&mut upload).await;
}

#[tokio::test]
async fn a_connection_past_the_last_slot_is_served_once_one_is_free() {
    let (address, _stop) = port(1, NEVER, NEVER).await;
    let mut first = TcpStream::connect(address).await.unwrap();
    // Served, so it has the slot.
    ask(&mut first, "/").await;

    assert!(!serves(address, Duration::from_millis(300)).await);
    drop(first);
    assert!(serves(address, PATIENCE).await);
}

#[tokio::test]
async fn a_caller_that_does_not_read_its_reply_loses_its_slot() {
    let (address, _stop) = port(1, NEVER, Duration::from_millis(500)).await;
    let mut unread = TcpStream::connect(address).await.unwrap();
    send(&mut unread, "/big").await;
    // It has begun, so the slot is taken.
    unread.read_exact(&mut [0; 12]).await.unwrap();

    assert!(serves(address, PATIENCE).await);
}

#[tokio::test]
async fn a_caller_that_reads_slowly_keeps_its_connection() {
    let unread = Duration::from_secs(2);
    let (address, _stop) = port(1, NEVER, unread).await;
    let mut slow = TcpStream::connect(address).await.unwrap();
    send(&mut slow, "/big").await;

    let start = Instant::now();
    let mut left = 32 << 20;
    let mut part = vec![0; 4 << 20];
    while left > 0 {
        // All of it takes longer than the time without any progress may be.
        tokio::time::sleep(unread / 6).await;
        let mut some = 0;
        while some < part.len() && left > some {
            let read = slow.read(&mut part[some..]).await.unwrap();
            assert_ne!(read, 0, "closed with {left} bytes left");
            some += read;
        }
        left = left.saturating_sub(some);
    }
    assert!(start.elapsed() > unread, "{:?}", start.elapsed());
}

#[test]
fn callers_get_a_quarter_of_the_descriptors() {
    for (limit, connections) in [
        (Some(1), 16),
        (Some(256), 64),
        (Some(1024), 256),
        (Some(4096), 1024),
        (Some(1 << 20), 4096),
        (Some(u64::MAX), 4096),
        // The limit cannot be read.
        (None, 64),
    ] {
        assert_eq!(for_callers(limit).connections, connections, "{limit:?}");
    }
}

#[test]
fn a_full_port_is_said_once_a_minute() {
    let start = Instant::now();
    let mut full = Full::default();
    assert!(full.say(start));
    assert!(!full.say(start + Duration::from_secs(59)));
    assert!(full.say(start + Duration::from_secs(60)));
}

/// A caller needs no key to send one, and could hold its memory for as long as
/// a head may take.
#[tokio::test]
async fn a_head_that_is_too_large_is_refused_before_its_end() {
    let (address, _stop) = port(8, NEVER, NEVER).await;
    let head = |bytes: usize| {
        let line = format!("x-filler: {}\r\n", "y".repeat(4000));
        format!(
            "GET / HTTP/1.1\r\nhost: localhost\r\n{}",
            line.repeat(bytes / line.len())
        )
    };
    let mut large = TcpStream::connect(address).await.unwrap();
    large.write_all(head(40_000).as_bytes()).await.unwrap();
    large.write_all(b"\r\n").await.unwrap();
    reply(&mut large).await;

    let mut endless = TcpStream::connect(address).await.unwrap();
    // The port may close before it has taken all of it.
    let _ = endless.write_all(head(200_000).as_bytes()).await;

    let mut said = Vec::new();
    let read = tokio::time::timeout(PATIENCE, endless.read_to_end(&mut said)).await;
    let read = read.expect("it waits for the end of the head");
    let said = String::from_utf8_lossy(&said);
    assert!(read.is_err() || said.starts_with("HTTP/1.1 431"), "{said}");
}
