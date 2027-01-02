//! What keys and projects have used in the windows of their limits, for the
//! pages of the web UI and for the alerts.

use std::collections::HashMap;

use crate::AppState;
use crate::admin::ApiError;
use crate::cost::Cost;
use crate::limits::{Metric, Window, window_start};
use crate::store::{KeyUse, Scope, Totals, Uncounted};

/// The default holds nothing: what is known when the read failed.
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
    cost_picos: f64,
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
    fn add(&mut self, used: &KeyUse, cost_picos: f64) {
        let to = &mut self.totals;
        to.requests += used.totals.requests;
        to.tokens = to.tokens.saturating_add(used.totals.tokens);
        to.cost_usd += used.totals.cost_usd;
        self.cost_picos += cost_picos;
        self.counted += used.counted;
        self.unpriced += used.unpriced;
        self.uncounted.add(used.uncounted);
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
            Metric::CostUsd => Totals::usd_from_picos(sum.cost_picos),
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

    pub async fn read(state: &AppState, windows: Vec<Window>) -> Result<Numbers, ApiError> {
        let now = state.clock.now();
        let mut sums: HashMap<(Window, Scope), Sum> = HashMap::new();
        for &window in &windows {
            let since = window_start(window, now);
            for (used, picos) in state.store.use_by_key_with_picos(since).await? {
                for scope in [Scope::Key(used.key_id), Scope::Project(used.project_id)] {
                    sums.entry((window, scope)).or_default().add(&used, picos);
                }
            }
        }
        Ok(Numbers { windows, sums })
    }
}
