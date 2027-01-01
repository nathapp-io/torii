use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::oneshot;
use torii::Setup;
use torii::cli::{self, Command};
use torii::log_file::{KEPT, LogFile, MAX_BYTES};
use torii::paths::Home;
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// How long the end of the process waits for a thread that is still in a call,
/// such as one for a database that a start was given up on.
const LINGER: Duration = Duration::from_millis(500);

fn main() -> ExitCode {
    // Before any secret is read. Without it torii works as well.
    if let Err(error) = torii::core_dumps::forbid() {
        eprintln!("torii: cannot turn core dumps off: {error}");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("torii: cannot start the runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let code = runtime.block_on(command_line());
    runtime.shutdown_timeout(LINGER);
    code
}

async fn command_line() -> ExitCode {
    let command = match cli::parse(std::env::args().skip(1).collect()) {
        Ok(command) => command,
        Err(code) => return code,
    };
    if !matches!(command, Command::Serve) {
        return cli::run(command, &Home::resolve()).await;
    }
    let file = match torii::log_file_named() {
        Ok(file) => file.map(|path| LogFile::new(path, MAX_BYTES, KEPT)),
        Err(error) => {
            eprintln!("torii: {error}");
            return ExitCode::FAILURE;
        }
    };
    // Colour codes would be noise in a file, the service's own among them.
    let colours = file.is_none() && std::io::stderr().is_terminal();
    let writer = match file {
        Some(file) => BoxMakeWriter::new(file),
        None => BoxMakeWriter::new(std::io::stderr),
    };
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(colours)
        .finish()
        .with(torii::log_filter())
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("torii: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// The handlers are installed before serving starts, so no signal is missed.
/// The first signal gives up a start, or drains the replies in flight; a second
/// one ends the drain.
async fn run() -> anyhow::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (early, abandon) = oneshot::channel();
    let (first, shutdown) = oneshot::channel();
    let (second, hurry) = oneshot::channel();
    tokio::spawn(async move {
        told(&mut terminate, &mut interrupt).await;
        // A send fails only when nothing waits for it any more.
        let _ = early.send(());
        let _ = first.send(());
        told(&mut terminate, &mut interrupt).await;
        let _ = second.send(());
    });
    let abandon = async move {
        let _ = abandon.await;
    };
    let shutdown = async move {
        let _ = shutdown.await;
    };
    let hurry = async move {
        let _ = hurry.await;
    };
    torii::serve_with(Setup::from_env()?, abandon, shutdown, hurry).await
}

/// The next signal to stop.
async fn told(terminate: &mut Signal, interrupt: &mut Signal) {
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}
