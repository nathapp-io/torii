//! Anyone on the machine can open connections to either port and send nothing.
//! That must not take the descriptors that the rest of torii needs.

use std::io;
use std::net::SocketAddr;
use std::os::unix::process::CommandExt;
use std::time::Duration;

use futures_util::future::join_all;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::starting::{self, STARTING};
use super::*;

/// The service's process has 256 under launchd; fewer make the point sooner.
const CHILD_DESCRIPTORS: libc::rlim_t = 128;
const FLOOD: usize = 300;

/// The soft limit of this process, set to `wanted` or as near as allowed.
fn set_descriptors(wanted: libc::rlim_t, only_raise: bool) -> io::Result<()> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both calls are given a whole `rlimit` of this frame.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if only_raise && limit.rlim_cur >= wanted {
        return Ok(());
    }
    limit.rlim_cur = wanted.min(limit.rlim_max);
    // SAFETY: as above.
    match unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[tokio::test]
async fn a_flood_of_idle_connections_leaves_forwarding_and_the_command() {
    set_descriptors(1024, true).unwrap();
    let upstream = FakeUpstream::start().await;
    let config = provider("prov", &upstream) + &ui(true, "127.0.0.1:0");
    let home = tempfile::TempDir::new().unwrap();
    let db = TestDb::new(home.path()).await;
    give_key(home.path());
    write_config(home.path(), &format!("{ANY_PORT}\n{config}"));
    let mut command = torii_serve(home.path());
    command.envs(db.envs());
    // SAFETY: between fork and exec it only reads and sets its own limit.
    unsafe { command.pre_exec(|| set_descriptors(CHILD_DESCRIPTORS, false)) };
    let starting = STARTING.read().await;
    let mut process = Served::start(&mut command);
    drop(starting);
    let address = ui_address(&process.log_so_far());

    // What the system does not queue is given up.
    let connect = || tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(address));
    let opened = join_all((0..FLOOD).map(|_| connect())).await;
    let held: Vec<TcpStream> = opened.into_iter().filter_map(|c| c.ok()?.ok()).collect();
    let flood = held.len();
    assert!(flood > CHILD_DESCRIPTORS as usize, "only {flood} connected");
    // The time to accept them, were it to accept them all.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let limit = Duration::from_secs(20);
    let status = tokio::time::timeout(limit, forward(home.path(), &process)).await;
    let mut command = torii(home.path());
    command.arg("ui");
    let ran = tokio::time::timeout(limit, starting::run(command)).await;
    let log = process.stop();

    assert_eq!(status.expect(&log), 200, "{log}");
    let ran = ran.expect(&log);
    assert!(ran.status.success(), "{log}");
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(said.starts_with("http://"), "{said}");
}

#[tokio::test]
async fn a_flood_of_idle_connections_to_the_callers_port_leaves_the_rest() {
    set_descriptors(1024, true).unwrap();
    let upstream = FakeUpstream::start().await;
    let config = provider("prov", &upstream) + &ui(true, "127.0.0.1:0");
    let home = tempfile::TempDir::new().unwrap();
    let db = TestDb::new(home.path()).await;
    give_key(home.path());
    write_config(home.path(), &format!("{ANY_PORT}\n{config}"));
    let mut command = torii_serve(home.path());
    command.envs(db.envs());
    // SAFETY: between fork and exec it only reads and sets its own limit.
    unsafe { command.pre_exec(|| set_descriptors(CHILD_DESCRIPTORS, false)) };
    let starting = STARTING.read().await;
    let mut process = Served::start(&mut command);
    drop(starting);
    let page = ui_address(&process.log_so_far());
    let address: SocketAddr = process.address.parse().unwrap();

    let connect = || tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(address));
    let opened = join_all((0..FLOOD).map(|_| connect())).await;
    let held: Vec<TcpStream> = opened.into_iter().filter_map(|c| c.ok()?.ok()).collect();
    let flood = held.len();
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The page and the command still have descriptors.
    let limit = Duration::from_secs(20);
    let served = tokio::time::timeout(limit, kept_alive(page)).await;
    let mut command = torii(home.path());
    command.arg("ui");
    let ran = tokio::time::timeout(limit, starting::run(command)).await;
    // Callers are served again as soon as the flood goes.
    drop(held);
    let status = tokio::time::timeout(limit, forward(home.path(), &process)).await;
    let log = process.stop();

    assert!(flood > 32, "only {flood} connected");
    served.expect(&log);
    assert!(ran.expect(&log).status.success(), "{log}");
    assert_eq!(status.expect(&log), 200, "{log}");
    let said = log.matches("every connection is in use").count();
    assert_eq!(said, 1, "{log}");
    assert!(log.contains("port=\"callers\" connections=32"), "{log}");
}

/// A connection that has had its page and is kept open.
async fn kept_alive(address: SocketAddr) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = b"GET / HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n";
    stream.write_all(request).await.unwrap();
    stream.read_exact(&mut [0; 12]).await.unwrap();
    stream
}

#[tokio::test]
async fn turning_it_off_with_every_connection_in_use_returns_at_once() {
    let gateway = TestGateway::start("").await;
    let home = gateway.home.path();
    reload(home, &ui(true, "127.0.0.1:0")).await;
    let address = open_address(&gateway);
    let mut held = Vec::new();
    for _ in 0..32 {
        held.push(kept_alive(address).await);
    }
    let one_more = tokio::time::timeout(Duration::from_millis(300), kept_alive(address));
    assert!(one_more.await.is_err(), "a 33rd connection is served");

    // Well under the time after which an idle connection ends by itself.
    let off = ui(false, "127.0.0.1:0");
    let limit = Duration::from_secs(5);
    let said = tokio::time::timeout(limit, reload(home, &off)).await;
    no_child_starting().await;

    assert_eq!(said.expect("the reload waits"), "ui: off\n");
    assert!(refused(address).await);
}

#[test]
fn the_service_may_have_more_descriptors_than_launchd_gives() {
    let plist = include_str!("../../deploy/io.torii.plist");
    let limit = "<key>SoftResourceLimits</key>\n    <dict>\n        \
                 <key>NumberOfFiles</key>\n        <integer>4096</integer>";
    assert!(plist.contains(limit), "{plist}");
}
