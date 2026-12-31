//! What was used, for the side list and the limit bars. Kept for a few seconds,
//! so that pages do not each ask the database again.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::watch;

use crate::AppState;
use crate::limits::Window;
pub(crate) use crate::numbers::{Numbers, Total};

/// How long what was read, or that it could not be, stands.
const KEPT: Duration = Duration::from_secs(5);
/// How long a page waits for what it asks of the database before it is shown
/// without.
pub(super) const WAIT: Duration = Duration::from_secs(2);

/// The last read, of one opening of the port.
#[derive(Default)]
pub(super) struct Cache {
    last: Mutex<Option<Asked>>,
}

struct Asked {
    windows: Vec<Window>,
    /// Empty while the read is under way.
    read: watch::Receiver<Option<Read>>,
}

pub(super) struct Read {
    at: SystemTime,
    numbers: Arc<Numbers>,
}

impl Read {
    fn stands(&self, now: SystemTime) -> bool {
        now.duration_since(self.at).is_ok_and(|age| age < KEPT)
    }
}

impl Asked {
    /// Whether a page may still use it. One under way always serves, so that a
    /// slow database is not asked again by every click.
    fn serves(&self, windows: &[Window], now: SystemTime) -> bool {
        let kept = match &*self.read.borrow() {
            // Its sender is gone only if it died without an answer.
            None => self.read.has_changed().is_ok(),
            Some(read) => read.stands(now),
        };
        kept && windows.iter().all(|window| self.windows.contains(window))
    }
}

impl Cache {
    /// Numbers of at least `windows`, or empty ones when they cannot be had in
    /// time.
    pub async fn numbers(&self, state: &AppState, windows: Vec<Window>) -> Arc<Numbers> {
        let mut read = self.ask(state, windows);
        let done = tokio::time::timeout(WAIT, read.wait_for(Option::is_some)).await;
        let numbers = match &done {
            Ok(Ok(read)) => read.as_ref().map(|read| read.numbers.clone()),
            _ => None,
        };
        numbers.unwrap_or_default()
    }

    /// What has been read and still stands, without waiting or asking; empty
    /// when there is none.
    pub fn at_hand(&self, now: SystemTime) -> Arc<Numbers> {
        // Nothing that holds the lock can leave it half changed.
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let numbers = last.as_ref().and_then(|asked| {
            let read = asked.read.borrow();
            let read = read.as_ref().filter(|read| read.stands(now))?;
            Some(read.numbers.clone())
        });
        numbers.unwrap_or_default()
    }

    /// The read that serves `windows`, started if there is none.
    pub(super) fn ask(
        &self,
        state: &AppState,
        windows: Vec<Window>,
    ) -> watch::Receiver<Option<Read>> {
        // Nothing that holds the lock can leave it half changed.
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let now = state.clock.now();
        if let Some(asked) = last.as_ref().filter(|asked| asked.serves(&windows, now)) {
            return asked.read.clone();
        }
        let (done, read) = watch::channel(None);
        *last = Some(Asked {
            windows: windows.clone(),
            read: read.clone(),
        });
        let state = state.clone();
        // In a task of its own, which goes on when the pages stop waiting.
        tokio::spawn(async move {
            // A failure has been logged by now, and is shown as no numbers.
            let numbers = Numbers::read(&state, windows).await.unwrap_or_default();
            let read = Read {
                at: state.clock.now(),
                numbers: Arc::new(numbers),
            };
            // Kept also when no page waits any more.
            done.send_replace(Some(read));
        });
        read
    }
}
