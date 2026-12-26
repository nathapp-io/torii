use std::io::IsTerminal;
use std::process::ExitCode;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;
use torii::cli::{self, Command};
use torii::paths::Home;

#[tokio::main]
async fn main() -> ExitCode {
    let command = match cli::parse(std::env::args().skip(1).collect()) {
        Ok(command) => command,
        Err(code) => return code,
    };
    if !matches!(command, Command::Serve) {
        return cli::run(command, &Home::resolve()).await;
    }
    let log = tracing_subscriber::fmt().with_writer(std::io::stderr);
    // Colour codes would be noise in the service's log file.
    if std::io::stderr().is_terminal() {
        log.init();
    } else {
        log.with_ansi(false).init();
    }
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("torii: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// The handlers are installed before serving starts, so no signal is missed.
/// The first signal drains the replies in flight; a second one ends the drain.
async fn run() -> anyhow::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (first, shutdown) = oneshot::channel();
    let (second, hurry) = oneshot::channel();
    tokio::spawn(async move {
        for told in [first, second] {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            // Fails only when serving has already ended.
            let _ = told.send(());
        }
    });
    let shutdown = async move {
        let _ = shutdown.await;
    };
    let hurry = async move {
        let _ = hurry.await;
    };
    torii::serve_with(Home::resolve(), shutdown, hurry).await
}
