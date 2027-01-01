//! Serving on a port that is chosen at bind and read from the log, so that no
//! test picks one and loses it to another before torii has it.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::task::JoinHandle as Task;
use torii::{Setup, serve};
use tracing::subscriber::NoSubscriber;

/// What a config of these tests says to listen on.
pub const ANY_PORT: &str = "listen = \"127.0.0.1:0\"";

/// The address in the log's `listening` line, once there is one.
fn address_in(log: &str) -> Option<String> {
    let line = log
        .lines()
        .find(|line| line.contains(" listening listen="))?;
    let (_, rest) = line.split_once(" listening listen=")?;
    rest.split_whitespace().next().map(str::to_string)
}

/// A `torii serve` process that listens. Killed when dropped.
pub struct Served {
    pub child: Child,
    pub address: String,
    log: Arc<Mutex<String>>,
    reader: Option<JoinHandle<()>>,
}

impl Served {
    /// Starts `command` and waits until it listens.
    pub fn start(command: &mut Command) -> Served {
        let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (listening, address) = mpsc::channel();
        // Read to the end, so that the process is never held up by its log.
        let log = Arc::new(Mutex::new(String::new()));
        let written = log.clone();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(address) = address_in(&line) {
                    // Nobody is left to tell once the start is given up.
                    let _ = listening.send(address);
                }
                let mut log = written.lock().unwrap();
                log.push_str(&line);
                log.push('\n');
            }
        });
        let address = address.recv_timeout(Duration::from_secs(60));
        let mut served = Served {
            child,
            address: String::new(),
            log,
            reader: Some(reader),
        };
        served.address = match address {
            Ok(address) => address,
            Err(_) => panic!("torii does not listen:\n{}", served.stop()),
        };
        served
    }

    /// Ends the process, if it still runs, and returns all it logged.
    pub fn stop(&mut self) -> String {
        self.child.kill().ok();
        self.child.wait().ok();
        let reader = self.reader.take().expect("stopped once");
        reader.join().unwrap();
        self.log_so_far()
    }

    /// What it has logged up to now.
    pub fn log_so_far(&self) -> String {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Serves in a task of this test's runtime, which must run on one thread, and
/// returns the address once it listens.
pub async fn serve_listening(
    setup: Setup,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> (Task<anyhow::Result<()>>, String) {
    let (server, log) = serve_logged(setup, shutdown).await;
    (server, address_in(&log).expect("it listens"))
}

/// `serve_listening`, with all that was logged until then in place of the
/// address.
pub async fn serve_logged(
    setup: Setup,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> (Task<anyhow::Result<()>>, String) {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // test's thread could be cached as disabled; a second one prevents that.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let server = tokio::spawn(serve(setup, shutdown));
    let waited = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let log = String::from_utf8_lossy(&captured.0.lock().unwrap()).into_owned();
            if address_in(&log).is_some() {
                return Some(log);
            }
            if server.is_finished() {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    match waited.await.expect("serve neither listens nor ends") {
        Some(log) => (server, log),
        None => panic!("serve ended: {:?}", server.await),
    }
}
