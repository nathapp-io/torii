//! Signing in with the browser of this machine: a loopback port waits for the
//! issuer to send it back with a code, which the gateway trades for tokens.

use std::io::{BufRead, IsTerminal};
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use hyper::Method;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use crate::admin::client::Client;
use crate::admin::{BrowserBack, NewBrowserLogin, PolledLogin, StartedBrowserLogin};
use crate::chatgpt::logins::LIFETIME;
use crate::cli::CliError;

/// How long the last page has to reach the browser.
const LAST_PAGE: Duration = Duration::from_secs(2);

/// What the issuer sends the browser back with.
#[derive(Deserialize)]
struct Answer {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

/// An answer to this sign-in: the code, or `None` when it was refused. The
/// browser waits for the status it is to be shown.
struct Back {
    code: Option<String>,
    shown: oneshot::Sender<StatusCode>,
}

struct Waiting {
    state: String,
    back: mpsc::Sender<Back>,
}

pub(in crate::cli) async fn run(
    provider: String,
    name: String,
    port: u16,
    client: &Client,
) -> Result<(), CliError> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await;
    let listener = listener.map_err(|_| CliError::CallbackPort(port))?;
    let bound = listener.local_addr();
    let port = bound.map_err(|_| CliError::CallbackPort(port))?.port();
    let new = NewBrowserLogin {
        provider,
        name,
        port,
    };
    let started: StartedBrowserLogin = client.send(Method::POST, "/logins/browser", &new).await?;

    let (back, mut answers) = mpsc::channel(1);
    let waiting = Arc::new(Waiting {
        state: started.state.clone(),
        back,
    });
    let app = Router::new()
        .route("/auth/callback", get(callback))
        .with_state(waiting);
    let (stop, stopped) = oneshot::channel::<()>();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let server = tokio::spawn(server.into_future());

    invite(&started.url);
    let ended = match tokio::time::timeout(LIFETIME, answers.recv()).await {
        Ok(Some(back)) => finish(&started, back, client).await,
        Ok(None) | Err(_) => Err(CliError::BrowserLate),
    };
    let _ = stop.send(());
    let _ = tokio::time::timeout(LAST_PAGE, server).await;
    if let Some(id) = ended? {
        eprintln!("signed in as account {id}");
    }
    Ok(())
}

async fn finish(
    started: &StartedBrowserLogin,
    back: Back,
    client: &Client,
) -> Result<Option<i64>, CliError> {
    let (status, ended) = match back.code {
        None => (StatusCode::BAD_REQUEST, Err(CliError::BrowserRefused)),
        Some(code) => {
            let target = format!("/logins/{}/finish", started.id);
            let state = started.state.clone();
            let body = BrowserBack { code, state };
            match client
                .send::<PolledLogin>(Method::POST, &target, &body)
                .await
            {
                Ok(done) => (StatusCode::OK, Ok(done.account_id)),
                Err(error) => (StatusCode::BAD_GATEWAY, Err(error.into())),
            }
        }
    };
    // The browser may be gone; the sign-in has ended all the same.
    let _ = back.shown.send(status);
    ended
}

async fn callback(State(waiting): State<Arc<Waiting>>, Query(answer): Query<Answer>) -> Response {
    // Anything on this machine can call this port; only the issuer's answer
    // to this sign-in has its state.
    if answer.state.as_deref() != Some(waiting.state.as_str()) {
        return page(
            StatusCode::BAD_REQUEST,
            "This is not the sign-in torii started.",
        );
    }
    if answer.error.is_none() && answer.code.is_none() {
        return page(StatusCode::BAD_REQUEST, "The address has no code.");
    }
    let (shown, status) = oneshot::channel();
    let code = answer.code.filter(|_| answer.error.is_none());
    if waiting.back.try_send(Back { code, shown }).is_err() {
        return page(StatusCode::CONFLICT, "This sign-in has been handled.");
    }
    match status.await {
        Ok(StatusCode::OK) => page(StatusCode::OK, "Signed in. You can close this page."),
        Ok(status) => page(
            status,
            "The sign-in failed. torii says why in the terminal.",
        ),
        Err(_) => page(StatusCode::CONFLICT, "This sign-in has been handled."),
    }
}

/// `words` are always torii's own, never something from the address.
fn page(status: StatusCode, words: &'static str) -> Response {
    let body = format!("<!DOCTYPE html><meta charset=\"utf-8\"><title>torii</title><p>{words}</p>");
    (status, [(CACHE_CONTROL, "no-store")], Html(body)).into_response()
}

/// Prints the link and, at a terminal, opens it once Enter is pressed.
fn invite(url: &str) {
    println!("{url}\n");
    if !std::io::stdin().is_terminal() {
        println!("Open this link in a browser on this machine to sign in.");
        return;
    }
    println!("Press Enter to open this link in your browser, or open it yourself on this machine.");
    println!("Without a browser here, stop this and use --device-code.");
    let url = url.to_string();
    // Not a task: a read that never ends must not hold up the end.
    std::thread::spawn(move || {
        let read = std::io::stdin().lock().read_line(&mut String::new());
        if read.is_ok_and(|bytes| bytes > 0) && !open(&url) {
            eprintln!("cannot open a browser; open the link yourself");
        }
    });
}

fn open(url: &str) -> bool {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = Command::new(opener);
    command.arg(url).stdin(Stdio::null());
    command.stdout(Stdio::null()).stderr(Stdio::null());
    command.status().is_ok_and(|status| status.success())
}
