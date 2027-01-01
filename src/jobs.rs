//! Work that goes on in the background for as long as the gateway runs.

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures_util::FutureExt;

/// So that one that fails at once does not fill the log.
const AGAIN_IN: Duration = Duration::from_secs(60);

/// Does the job that `start` begins, which has no end of its own. When it ends
/// all the same, by a panic, that is logged and it begins anew.
///
/// What the panic said is on stderr only, as it may hold anything.
pub(crate) async fn keep_doing<F>(job: &'static str, start: impl Fn() -> F)
where
    F: Future<Output = ()>,
{
    loop {
        // Nothing of a run is used in the next one, but for what requests share
        // too, and go on using after a panic all the same.
        let _ = AssertUnwindSafe(start()).catch_unwind().await;
        let again_in_seconds = AGAIN_IN.as_secs();
        tracing::error!(job, again_in_seconds, "a background job ended unexpectedly");
        tokio::time::sleep(AGAIN_IN).await;
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_job_that_panics_is_logged_and_begins_anew() {
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let started = Arc::new(AtomicU32::new(0));
        let counted = started.clone();
        let job = keep_doing("counting", move || {
            let time = counted.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(time > 0, "a secret");
                std::future::pending().await
            }
        });
        let job = tokio::spawn(job);

        tokio::time::sleep(AGAIN_IN / 2).await;
        assert_eq!(started.load(Ordering::SeqCst), 1, "it begins anew at once");
        tokio::time::sleep(AGAIN_IN * 10).await;

        assert_eq!(started.load(Ordering::SeqCst), 2);
        assert!(!job.is_finished());
        let log = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("ERROR") && log.contains("counting"), "{log}");
        assert!(!log.contains("a secret"), "{log}");
    }
}
