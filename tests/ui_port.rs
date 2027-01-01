//! The web UI's port, which opens, moves and closes while the gateway runs.

mod common;
#[path = "ui_port/idle.rs"]
mod idle;
#[path = "ui_port/starting.rs"]
mod starting;

use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant};

use common::{
    ANY_PORT, Canned, FakeUpstream, Served, TestDb, TestGateway, give_key, serve_logged, setup,
    torii, torii_serve,
};
use starting::{STARTING, no_child_starting};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use torii::admin::client::Client;
use torii::admin::{AccountInfo, CreatedKey, NewAccount, NewKey};
use torii::config::Config;
use torii::live::{ReloadError, UiChange};
use torii::ui::UiState;

/// What the port says to one who is not signed in.
const PAGE: &str = "Run <code>torii ui</code> to get a sign-in link";

fn provider(id: &str, upstream: &FakeUpstream) -> String {
    format!(
        "[providers.{id}]\nbase_url = \"http://{}\"\n",
        upstream.addr
    )
}

fn ui(enabled: bool, listen: impl std::fmt::Display) -> String {
    format!("[ui]\nenabled = {enabled}\nlisten = \"{listen}\"\n")
}

/// A port that the system had free a moment ago, for a test that must know it
/// before torii has it.
fn free_port() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

/// A port that stays taken while the listener is kept.
fn taken_port() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

/// Replaced whole, so that no reload reads half a file.
fn write_config(home: &Path, text: &str) {
    let written = home.join("config.new");
    std::fs::write(&written, text).unwrap();
    std::fs::rename(written, home.join("config.toml")).unwrap();
}

/// `torii reload`, to its end.
async fn reload_command(home: &Path) -> Output {
    let mut command = torii(home);
    command.arg("reload");
    starting::run(command).await
}

/// `torii reload` of `config`, which must succeed: what it printed.
async fn reload(home: &Path, config: &str) -> String {
    write_config(home, config);
    let ran = reload_command(home).await;
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{stderr}");
    String::from_utf8(ran.stdout).unwrap()
}

fn open_address(gateway: &TestGateway) -> SocketAddr {
    match gateway.gateway.ui().state() {
        UiState::Open { address } => address,
        other => panic!("the UI is not open: {other:?}"),
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// On a connection of its own: the status and the body of `/`.
async fn page(address: SocketAddr) -> (u16, String) {
    let reply = client().get(format!("http://{address}/")).send().await;
    let reply = reply.unwrap();
    (reply.status().as_u16(), reply.text().await.unwrap())
}

async fn assert_open(address: SocketAddr) {
    let (status, body) = page(address).await;
    assert!(status == 401 && body.contains(PAGE), "{status}: {body}");
}

async fn refused(address: SocketAddr) -> bool {
    let connected = TcpStream::connect(address).await;
    connected.is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
}

/// A `torii serve` of its own over `config`, on the database under test.
async fn served(config: &str) -> (tempfile::TempDir, TestDb, Served) {
    let home = tempfile::TempDir::new().unwrap();
    let db = TestDb::new(home.path()).await;
    give_key(home.path());
    write_config(home.path(), &format!("{ANY_PORT}\n{config}"));
    let starting = STARTING.read().await;
    let served = Served::start(torii_serve(home.path()).envs(db.envs()));
    drop(starting);
    (home, db, served)
}

/// The status of one forwarded request to a process that has no key yet.
async fn forward(home: &Path, served: &Served) -> u16 {
    let operator = Client::connect_to(&home.join("admin.sock")).unwrap();
    let account = NewAccount {
        provider: "prov".to_string(),
        name: "one".to_string(),
        secret: "sk-one".to_string().into(),
    };
    let added: Result<AccountInfo, _> = operator
        .send(hyper::Method::POST, "/accounts", &account)
        .await;
    assert!(added.is_ok());
    let new = NewKey {
        project: None,
        label: "caller".to_string(),
        providers: None,
        limits: Vec::new(),
        expires: None,
    };
    let made: Result<CreatedKey, _> = operator.send(hyper::Method::POST, "/keys", &new).await;
    let Ok(made) = made else {
        panic!("no key was made");
    };
    let url = format!("http://{}/p/prov/v1/messages", served.address);
    let request = client().post(url).header("x-api-key", made.key).body("{}");
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn wildcard_ui_warns_and_refuses_a_non_loopback_host() {
    let config = "[ui]\nenabled = true\nlisten = \"0.0.0.0:0\"\nallow_non_loopback = true";
    let (_home, _db, mut process) = served(config).await;
    let log = process.log_so_far();
    let warning = "the web UI listens beyond this machine; only let trusted networks reach it";
    assert_eq!(log.matches(warning).count(), 1, "{log}");
    let address = ui_address(&log);
    let response = client()
        .get(format!("http://{address}/"))
        .header("Host", format!("192.0.2.1:{}", address.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    process.stop();
}

#[tokio::test]
async fn wildcard_ui_reload_warns_but_loopback_does_not() {
    // Opted in, but still on loopback: nothing beyond this machine reaches it.
    let loopback = format!("{}allow_non_loopback = true\n", ui(true, "127.0.0.1:0"));
    let (home, _db, mut process) = served(&loopback).await;
    assert!(process.log_so_far().contains("web UI open"));
    let warning = "the web UI listens beyond this machine; only let trusted networks reach it";
    assert!(!process.log_so_far().contains(warning));
    reload(
        home.path(),
        &format!(
            "{ANY_PORT}\n[ui]\nenabled = true\nlisten = \"0.0.0.0:0\"\nallow_non_loopback = true"
        ),
    )
    .await;
    let log = process.log_so_far();
    assert_eq!(log.matches(warning).count(), 1, "{log}");
    process.stop();
}

#[tokio::test]
async fn the_port_is_closed_by_default() {
    let upstream = FakeUpstream::start().await;
    let prov = provider("prov", &upstream);
    let (_home, _db, mut process) = served(&prov).await;
    let log = process.stop();
    assert!(!log.contains("web UI"), "{log}");
    let gateway = TestGateway::start(&prov).await;
    assert_eq!(gateway.gateway.ui().state(), UiState::Off);
    let address = free_port();

    let config = format!("{prov}[ui]\nlisten = \"{address}\"\n");
    let said = reload(gateway.home.path(), &config).await;

    assert_eq!(said, "nothing changed\n");
    assert_eq!(gateway.gateway.ui().state(), UiState::Off);
    assert!(refused(address).await);
}

#[tokio::test]
async fn a_reload_opens_and_closes_it() {
    let gateway = TestGateway::start("").await;
    let home = gateway.home.path();

    let on = reload(home, &ui(true, "127.0.0.1:0")).await;
    let address = open_address(&gateway);
    assert_open(address).await;
    let same = reload(home, &ui(true, "127.0.0.1:0")).await;
    // What is open is known by the configured address, not the bound one.
    assert_eq!(open_address(&gateway), address);
    let off = reload(home, &ui(false, "127.0.0.1:0")).await;
    no_child_starting().await;

    assert!(refused(address).await);
    assert_eq!(gateway.gateway.ui().state(), UiState::Off);
    assert_eq!(
        (on.as_str(), same.as_str(), off.as_str()),
        ("ui: on\n", "nothing changed\n", "ui: off\n")
    );
}

#[tokio::test]
async fn the_ui_line_follows_the_providers() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start("").await;
    let config = provider("prov", &upstream) + &ui(true, "127.0.0.1:0");

    let said = reload(gateway.home.path(), &config).await;

    assert_eq!(said, "added: prov\nui: on\n");
}

#[tokio::test]
async fn the_settings_line_sits_between_the_providers_and_the_ui() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start("").await;
    let config = format!(
        "trusted_proxies = [\"192.0.2.10\"]\n[stop]\nwait_secs = 5\n{}{}",
        provider("prov", &upstream),
        ui(true, "127.0.0.1:0")
    );

    let said = reload(gateway.home.path(), &config).await;

    assert_eq!(
        said,
        "added: prov\nsettings: stop, trusted_proxies\nui: on\n"
    );
}

#[tokio::test]
async fn a_stream_runs_through_opening_and_closing() {
    let upstream = FakeUpstream::start().await;
    let prov = provider("prov", &upstream);
    let gateway = TestGateway::start(&prov).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    let chunks = vec![b"first".to_vec(), b"second".to_vec()];
    let resume = upstream.enqueue_paused(Canned::new(200, &[], chunks));
    let request = client().post(gateway.url("/p/prov/v1/messages"));
    let mut reply = request.header("x-api-key", &key).send().await.unwrap();
    assert_eq!(reply.chunk().await.unwrap().unwrap(), "first");

    let home = gateway.home.path();
    reload(home, &(prov.clone() + &ui(true, "127.0.0.1:0"))).await;
    reload(home, &(prov + &ui(false, "127.0.0.1:0"))).await;
    resume.send(()).unwrap();

    assert_eq!(reply.bytes().await.unwrap(), "second");
}

#[tokio::test]
async fn a_taken_port_at_start_is_logged_and_forwarding_works() {
    let upstream = FakeUpstream::start().await;
    let (_holder, address) = taken_port();
    let config = provider("prov", &upstream) + &ui(true, address);

    let (home, _db, mut process) = served(&config).await;
    let status = forward(home.path(), &process).await;
    let log = process.stop();

    assert_eq!(status, 200);
    let errors: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(" ERROR "))
        .collect();
    assert_eq!(errors.len(), 1, "{log}");
    assert!(errors[0].contains("cannot open the web UI"), "{log}");
    assert!(errors[0].contains(&format!("address={address}")), "{log}");
    assert!(errors[0].contains("reason="), "{log}");
}

#[tokio::test]
async fn a_later_reload_tries_a_taken_port_again() {
    let (holder, address) = taken_port();
    let (home, _db, mut process) = served(&ui(true, address)).await;
    let while_taken = reload_command(home.path()).await;
    drop(holder);
    no_child_starting().await;

    let first = reload_command(home.path()).await;
    assert_open(address).await;
    let second = reload_command(home.path()).await;

    assert!(!while_taken.status.success());
    assert_eq!(String::from_utf8_lossy(&first.stdout), "ui: on\n");
    assert_eq!(String::from_utf8_lossy(&second.stdout), "nothing changed\n");
    let log = process.stop();
    assert!(log.contains("ui=\"on\""), "{log}");
}

#[tokio::test]
async fn a_taken_port_refuses_the_whole_reload() {
    let upstream = FakeUpstream::start().await;
    let prov = provider("prov", &upstream);
    let gateway = TestGateway::start(&prov).await;
    let key = gateway.key("caller").await;
    let home = gateway.home.path();
    let (_holder, taken) = taken_port();
    let more = prov.clone() + &provider("more", &upstream);
    // From a closed port, which stays closed.
    write_config(home, &(more.clone() + &ui(true, taken)));
    let from_closed = gateway.gateway.reload().await;
    assert!(matches!(from_closed, Err(ReloadError::Ui { .. })));
    assert_eq!(gateway.gateway.ui().state(), UiState::Off);
    reload(home, &(prov + &ui(true, "127.0.0.1:0"))).await;
    let address = open_address(&gateway);
    write_config(home, &(more + &ui(true, taken)));

    let ran = reload_command(home).await;

    assert_eq!(ran.status.code(), Some(1));
    let stderr = String::from_utf8(ran.stderr).unwrap();
    let start = format!("torii: the web UI cannot listen on {taken}: ");
    assert!(stderr.starts_with(&start), "{stderr}");
    let end = "; nothing was applied\nthe config in use is unchanged\n";
    assert!(stderr.ends_with(end), "{stderr}");
    assert_eq!(open_address(&gateway), address);
    assert_open(address).await;
    let request = client().post(gateway.url("/p/more/v1/messages"));
    let reply = request.header("x-api-key", &key).send().await.unwrap();
    assert_eq!(reply.status(), 404);
}

#[tokio::test]
async fn moving_the_port_closes_the_old_one() {
    let gateway = TestGateway::start("").await;
    let home = gateway.home.path();
    reload(home, &ui(true, "127.0.0.1:0")).await;
    let old = open_address(&gateway);
    let new = free_port();

    let said = reload(home, &ui(true, new)).await;

    assert_eq!(said, "ui: moved\n");
    assert_eq!(open_address(&gateway), new);
    no_child_starting().await;
    assert!(refused(old).await);
    assert_open(new).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_reloads_at_once_leave_one_port() {
    let gateway = TestGateway::start("").await;
    let home = gateway.home.path();
    // Throughout: the port is closed and bound again many times.
    let _alone = STARTING.write().await;
    // One port for all, so that a listener left behind refuses a later one.
    let address = free_port();

    let mut reloads = Vec::new();
    for turn in 0..20 {
        write_config(home, &ui(turn % 2 == 1, address));
        let gateway = gateway.gateway.clone();
        reloads.push(tokio::spawn(async move { gateway.reload().await }));
    }
    let mut changes = Vec::new();
    for done in reloads {
        changes.extend(done.await.unwrap().unwrap().ui);
    }

    let enabled = Config::load(&home.join("config.toml")).unwrap().ui.enabled;
    assert!(enabled, "the last file written has it on");
    assert_eq!(open_address(&gateway), address);
    assert_open(address).await;
    // Every opening but the last was closed again.
    let ons = changes.iter().filter(|change| **change == UiChange::On);
    let offs = changes.iter().filter(|change| **change == UiChange::Off);
    assert_eq!(ons.count(), offs.count() + 1, "{changes:?}");
}

/// The address in the log's line about the open UI.
fn ui_address(log: &str) -> SocketAddr {
    let line = log.lines().find(|line| line.contains("web UI open"));
    let (_, address) = line.unwrap().split_once("address=").unwrap();
    address.trim().parse().unwrap()
}

#[tokio::test]
async fn shutdown_does_not_wait_for_an_open_page() {
    let (_home, _db, mut process) = served(&ui(true, "127.0.0.1:0")).await;
    let log = process.log_so_far();
    assert!(log.contains(" INFO "), "{log}");
    let mut page = TcpStream::connect(ui_address(&log)).await.unwrap();
    let request = b"GET / HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n";
    page.write_all(request).await.unwrap();
    let mut reply = Vec::new();
    while !reply.ends_with(b"</html>") {
        let mut chunk = [0; 1024];
        let read = page.read(&mut chunk).await.unwrap();
        assert!(read > 0, "the page was cut short");
        reply.extend_from_slice(&chunk[..read]);
    }
    assert!(String::from_utf8_lossy(&reply).contains(PAGE));

    let stopping = Instant::now();
    let pid = libc::pid_t::try_from(process.child.id()).unwrap();
    // SAFETY: signals the process this test started and still holds.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let status = process.child.wait().unwrap();

    // Well under the 3 seconds that replies in flight are given.
    assert!(stopping.elapsed() < Duration::from_millis(2500));
    assert!(status.success());
}

#[tokio::test]
async fn dropping_the_gateway_closes_the_port() {
    let home = tempfile::TempDir::new().unwrap();
    let db = TestDb::new(home.path()).await;
    give_key(home.path());
    write_config(
        home.path(),
        &format!("{ANY_PORT}\n{}", ui(true, "127.0.0.1:0")),
    );
    let setup = setup(home.path(), &db);
    let (server, log) = serve_logged(setup, std::future::pending()).await;
    let (_, address) = log.split_once("web UI open address=").expect("no UI");
    let address = address.split_whitespace().next().unwrap().parse().unwrap();
    assert_open(address).await;

    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());

    // Aborted tasks end when the runtime next gets to them.
    let closed = async {
        while !refused(address).await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(10), closed).await;
    assert!(waited.is_ok(), "the port is still open");
}
