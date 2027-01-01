//! What the requests under way take: a place each, and memory for the bodies
//! that are kept for another attempt. Counted in memory, for this instance.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::store::Scope;

const SAID_EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Load {
    /// Keys and projects with none are left out, so it stays small.
    under_way: Mutex<HashMap<Scope, u32>>,
    bodies: AtomicU64,
    /// When the log was last told that there is no more memory for bodies.
    said: Mutex<Option<Instant>>,
}

impl Load {
    /// A place for a request of a key in a project, each given with the cap
    /// that holds for it, or whose cap is reached and which it is. All are
    /// counted, also without a cap, so that one set later knows of them.
    pub fn enter(
        self: &Arc<Self>,
        key: (i64, Option<u32>),
        project: (i64, Option<u32>),
    ) -> Result<Slot, (Scope, u32)> {
        let scopes = [Scope::Key(key.0), Scope::Project(project.0)];
        let mut under_way = self.counts();
        for (scope, cap) in scopes.into_iter().zip([key.1, project.1]) {
            let now = under_way.get(&scope).copied().unwrap_or_default();
            if let Some(cap) = cap.filter(|cap| now >= *cap) {
                return Err((scope, cap));
            }
        }
        for scope in scopes {
            *under_way.entry(scope).or_default() += 1;
        }
        let load = self.clone();
        Ok(Slot { load, scopes })
    }

    /// Of all keys: each request is in one project.
    pub fn all_under_way(&self) -> u64 {
        let counts = self.counts();
        let projects = counts
            .iter()
            .filter(|(scope, _)| matches!(scope, Scope::Project(_)));
        projects.map(|(_, count)| u64::from(*count)).sum()
    }

    pub fn under_way(&self, scope: Scope) -> u32 {
        self.counts().get(&scope).copied().unwrap_or_default()
    }

    /// Memory for one body, of which nothing is taken yet. All of them
    /// together get at most `budget` bytes.
    pub fn kept(self: &Arc<Self>, budget: u64) -> Kept {
        Kept {
            load: self.clone(),
            budget,
            bytes: 0,
        }
    }

    /// Whether the log is to be told at `now` that the budget is used up.
    fn is_news(&self, now: Instant) -> bool {
        let mut said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        let news = said.is_none_or(|at| now.duration_since(at) >= SAID_EVERY);
        if news {
            *said = Some(now);
        }
        news
    }

    pub fn body_bytes(&self) -> u64 {
        self.bodies.load(Ordering::SeqCst)
    }

    fn counts(&self) -> MutexGuard<'_, HashMap<Scope, u32>> {
        // Nothing that holds the lock can leave it half changed.
        self.under_way
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// A request's place, free again when this is dropped.
pub struct Slot {
    load: Arc<Load>,
    scopes: [Scope; 2],
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut under_way = self.load.counts();
        for scope in &self.scopes {
            if let Some(count) = under_way.get_mut(scope) {
                *count -= 1;
                if *count == 0 {
                    under_way.remove(scope);
                }
            }
        }
    }
}

/// The memory a body takes, given back when this is dropped.
pub struct Kept {
    load: Arc<Load>,
    budget: u64,
    bytes: u64,
}

impl Kept {
    /// Takes `more` bytes, or none and says so when they are not to be had.
    pub fn grow(&mut self, more: u64) -> bool {
        let within = |taken: u64| taken.checked_add(more).filter(|sum| *sum <= self.budget);
        let took = self
            .load
            .bodies
            .try_update(Ordering::SeqCst, Ordering::SeqCst, within)
            .is_ok();
        if took {
            self.bytes += more;
        } else if self.load.is_news(Instant::now()) {
            tracing::warn!(
                "request bodies take all of `load.body_memory_mb`; further ones are sent to \
                 one account, with no retry"
            );
        }
        took
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.load.bodies.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests;
