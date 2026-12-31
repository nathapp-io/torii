//! What keys and projects have used in the windows of their limits, for the
//! side list and the limit bars. Kept for a few seconds, so that pages do not
//! each ask the database again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::watch;

use crate::AppState;
use crate::admin::ApiError;
use crate::cost::Cost;
use crate::limits::{Metric, Window, window_start};
use crate::store::{KeyUse, Scope, Totals, Uncounted};

/// How long what was read, or that it could not be, stands.
const KEPT: Duration = Duration::from_secs(5);
/// How long a page waits for what it asks of the database before it is shown
/// without.
pub(super) const WAIT: Duration = Duration::from_secs(2);

/// The default holds nothing: what every page shows when the read failed.
#[derive(Default)]
pub(crate) struct Numbers {
    /// The windows that were read.
    windows: Vec<Window>,
    sums: HashMap<(Window, Scope), Sum>,
}

/// What one scope used in one window.
#[derive(Default)]
struct Sum {
    totals: Totals,
    /// Requests with a token count, and those of them with no cost.
    counted: u64,
    unpriced: u64,
    uncounted: Uncounted,
}

/// What all projects used in one window.
pub(crate) struct Total {
    pub requests: u64,
    pub cost: Cost,
    /// Requests that may be billed and have no cost.
    pub uncounted: u64,
}

impl Sum {
    fn add(&mut self, used: &KeyUse) {
        let to = &mut self.totals;
        to.requests += used.totals.requests;
        to.tokens = to.tokens.saturating_add(used.totals.tokens);
        to.cost_usd += used.totals.cost_usd;
        self.counted += used.counted;
        self.unpriced += used.unpriced;
        self.uncounted.tokens += used.uncounted.tokens;
        self.uncounted.cost += used.uncounted.cost;
    }
}

impl Numbers {
    /// Whether the read failed or was too slow, so that nothing is known.
    pub fn missing(&self) -> bool {
        self.windows.is_empty()
    }

    /// `None` when the window was not read.
    pub fn used(&self, scope: Scope, window: Window, metric: Metric) -> Option<f64> {
        if !self.windows.contains(&window) {
            return None;
        }
        let sum = self.sums.get(&(window, scope));
        Some(sum.map_or(0.0, |sum| match metric {
            Metric::Requests => sum.totals.requests as f64,
            Metric::Tokens => sum.totals.tokens as f64,
            Metric::CostUsd => sum.totals.cost_usd,
        }))
    }

    /// How much of what was spent in the window has a price.
    pub fn cost(&self, scope: Scope, window: Window) -> Cost {
        let sum = self.sums.get(&(window, scope));
        sum.map_or(Cost::None, |sum| {
            Cost::of(sum.totals.cost_usd, sum.counted, sum.unpriced)
        })
    }

    /// How many requests in the window may be billed and are in no sum.
    pub fn uncounted(&self, scope: Scope, window: Window) -> Uncounted {
        let sum = self.sums.get(&(window, scope));
        sum.map_or_else(Uncounted::default, |sum| sum.uncounted)
    }

    /// What all projects used in the window; `None` when it was not read.
    pub fn total(&self, window: Window) -> Option<Total> {
        if !self.windows.contains(&window) {
            return None;
        }
        let mut all = Sum::default();
        for ((of, scope), sum) in &self.sums {
            if *of == window && matches!(scope, Scope::Project(_)) {
                all.totals.requests += sum.totals.requests;
                all.totals.cost_usd += sum.totals.cost_usd;
                all.counted += sum.counted;
                all.unpriced += sum.unpriced;
                all.uncounted.cost += sum.uncounted.cost;
            }
        }
        Some(Total {
            requests: all.totals.requests,
            cost: Cost::of(all.totals.cost_usd, all.counted, all.unpriced),
            uncounted: all.uncounted.cost,
        })
    }

    async fn read(state: &AppState, windows: Vec<Window>) -> Result<Numbers, ApiError> {
        let now = state.clock.now();
        let mut sums: HashMap<(Window, Scope), Sum> = HashMap::new();
        for &window in &windows {
            let since = window_start(window, now);
            for used in state.store.use_by_key(since).await? {
                for scope in [Scope::Key(used.key_id), Scope::Project(used.project_id)] {
                    sums.entry((window, scope)).or_default().add(&used);
                }
            }
        }
        Ok(Numbers { windows, sums })
    }
}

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
