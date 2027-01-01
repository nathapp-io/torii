//! What ends a session, and when no link is given.

use std::net::TcpListener;
use std::process::Output;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::ui::*;
use crate::common::{ANY_PORT, Served, TestDb, TestGateway, give_key, torii, torii_serve};

const UI_OFF: &str = "[ui]\nenabled = false\nlisten = \"127.0.0.1:0\"\n";

#[tokio::test]
async fn sign_out_clears_the_cookie_and_ends_the_session() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;

    let out = ui.sign_out(&session).await;

    assert_eq!(out.status, 200);
    let cleared = format!(
        "torii=; Path={}; Max-Age=0; HttpOnly; SameSite=Strict",
        session.path
    );
    assert_eq!(out.header("set-cookie"), Some(cleared.as_str()));
    let after = ui.get(&session.path, Some(&session.cookie)).await;
    assert_eq!(after.status, 401);
}

#[tokio::test]
async fn closing_the_port_ends_its_sessions_and_codes() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let code = ui.code().await;

    reload(&ui.gateway, UI_OFF).await;
    reload(&ui.gateway, UI_ON).await;
    let ui = Ui {
        address: open_address(&ui.gateway),
        gateway: ui.gateway,
    };

    let after = ui.get(&session.path, Some(&session.cookie)).await;
    assert_eq!(after.status, 401);
    assert_eq!(ui.login(&code).await.status, 401);
}

#[tokio::test]
async fn moving_the_port_ends_its_sessions_and_codes() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let code = ui.code().await;

    // Another address, so another opening, on a port the system chooses.
    reload(&ui.gateway, "[ui]\nenabled = true\nlisten = \"[::1]:0\"\n").await;
    let ui = Ui {
        address: open_address(&ui.gateway),
        gateway: ui.gateway,
    };

    let after = ui.get(&session.path, Some(&session.cookie)).await;
    assert_eq!(after.status, 401);
    assert_eq!(ui.login(&code).await.status, 401);
    let new = ui.sign_in().await;
    assert_eq!(ui.get(&new.path, Some(&new.cookie)).await.status, 200);
}

#[tokio::test]
async fn a_reload_that_leaves_the_port_keeps_the_sessions() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;

    reload(&ui.gateway, UI_ON).await;

    let after = ui.get(&session.path, Some(&session.cookie)).await;
    assert_eq!(after.status, 200);
}

#[tokio::test]
async fn a_request_still_under_way_finds_its_session_ended() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let body = format!("token={}", ui.token(&session).await);
    let head = format!(
        "POST {}sign-out HTTP/1.1\r\nhost: {}\r\norigin: {}\r\ncookie: {}\r\n\
         content-type: application/x-www-form-urlencoded\r\ncontent-length: {}\r\n\
         expect: 100-continue\r\nconnection: close\r\n\r\n",
        session.path,
        ui.host(),
        ui.origin(),
        session.cookie,
        body.len()
    );
    let mut stream = TcpStream::connect(ui.address).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    // Sent once the body is waited for, so the request is being served.
    let mut go_on = [0; 25];
    stream.read_exact(&mut go_on).await.unwrap();
    assert!(go_on.starts_with(b"HTTP/1.1 100 "));

    reload(&ui.gateway, UI_OFF).await;
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();

    assert_eq!(Reply::parse(&reply).status, 401, "{reply}");
}

/// `torii ui` from `home`, off the runtime's thread so that a gateway in this
/// process can answer it.
async fn ui_command(home: &std::path::Path) -> Output {
    let mut command = torii(home);
    command.arg("ui");
    let ran = tokio::task::spawn_blocking(move || command.output().unwrap());
    ran.await.unwrap()
}

fn assert_refused(ran: &Output, message: &str) {
    assert_eq!(ran.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "");
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(stderr.starts_with(message), "{stderr}");
}

#[tokio::test]
async fn the_command_prints_a_link_that_signs_in() {
    let ui = Ui::open().await;

    let ran = ui_command(ui.gateway.home.path()).await;

    assert!(ran.status.success());
    let said = String::from_utf8(ran.stdout).unwrap();
    let link = format!("http://{}/login?code=", ui.address);
    let code = said.lines().next().unwrap().strip_prefix(&link).unwrap();
    let port = ui.address.port();
    let expected = format!(
        "{link}{code}\n\
         The link works once, within 2 minutes.\n\
         From another machine, run this there first: \
         ssh -o ExitOnForwardFailure=yes -L 127.0.0.1:{port}:127.0.0.1:{port} <this-host>\n"
    );
    assert_eq!(said, expected);
    assert_eq!(ui.login(code).await.status, 303);
}

#[tokio::test]
async fn the_command_writes_an_ipv6_forward_a_shell_takes() {
    let gateway = TestGateway::start("").await;
    reload(&gateway, "[ui]\nenabled = true\nlisten = \"[::1]:0\"\n").await;
    let port = open_address(&gateway).port();

    let ran = ui_command(gateway.home.path()).await;

    let said = String::from_utf8(ran.stdout).unwrap();
    assert!(said.starts_with(&format!("http://[::1]:{port}/login?code=")));
    let forward =
        format!("ssh -o ExitOnForwardFailure=yes -L '[::1]:{port}:[::1]:{port}' <this-host>\n");
    assert!(said.ends_with(&forward), "{said}");
}

#[tokio::test]
async fn no_code_is_given_while_the_port_is_off() {
    let gateway = TestGateway::start("").await;
    let off = "torii: the web UI is off; set `enabled = true` under `[ui]` in \
               the config file and run `torii reload`\n";

    assert_refused(&ui_command(gateway.home.path()).await, off);
    reload(&gateway, UI_ON).await;
    reload(&gateway, UI_OFF).await;
    assert_refused(&ui_command(gateway.home.path()).await, off);
}

#[tokio::test]
async fn no_code_is_given_when_the_port_was_taken_at_start() {
    let holder = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = holder.local_addr().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let db = TestDb::new(home.path()).await;
    give_key(home.path());
    let config = format!("{ANY_PORT}\n[ui]\nenabled = true\nlisten = \"{address}\"\n");
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let _served = Served::start(torii_serve(home.path()).envs(db.envs()));

    let ran = ui_command(home.path()).await;

    let start = format!("torii: the web UI could not listen on {address}: ");
    assert_refused(&ran, &start);
    let stderr = String::from_utf8_lossy(&ran.stderr);
    let end = "; free the port or change `ui.listen`, then run `torii reload`\n";
    assert!(stderr.ends_with(end), "{stderr}");
}
