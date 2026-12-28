//! Keeping children and closed ports apart. A child being started holds every
//! socket of this process until it runs its program, so a port just closed can
//! still seem open, and cannot be bound again.

use std::process::{Command, Output, Stdio};

use tokio::sync::RwLock;

/// Held shared while a child starts.
pub static STARTING: RwLock<()> = RwLock::const_new(());

/// Returns once no child is being started: what was closed before is closed.
pub async fn no_child_starting() {
    drop(STARTING.write().await);
}

/// Runs `command` to its end, off the runtime's thread so that a gateway in
/// this process can answer it.
pub async fn run(mut command: Command) -> Output {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let starting = STARTING.read().await;
    let child = command.spawn().unwrap();
    drop(starting);
    let ran = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap());
    ran.await.unwrap()
}
