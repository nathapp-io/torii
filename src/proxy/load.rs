//! What the requests under way take: a place each, and memory for the bodies
//! that are kept for another attempt. Counted in memory, for this instance.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::config::LoadConfig;
use crate::store::Scope;

#[derive(Default)]
pub struct Load {
    /// Keys and projects with none are left out, so it stays small.
    under_way: Mutex<HashMap<Scope, u32>>,
    bodies: AtomicU64,
}

impl Load {
    /// A place for a request, or whose cap is reached. All are counted, also
    /// without a cap, so that one set by a reload knows of them.
    pub fn enter(
        self: &Arc<Self>,
        key_id: i64,
        project_id: i64,
        config: &LoadConfig,
    ) -> Result<Slot, Scope> {
        let scopes = [Scope::Key(key_id), Scope::Project(project_id)];
        let caps = [config.parallel_per_key, config.parallel_per_project];
        let mut under_way = self.counts();
        for (scope, cap) in scopes.into_iter().zip(caps) {
            let now = under_way.get(&scope).copied().unwrap_or_default();
            if cap.is_some_and(|cap| now >= cap) {
                return Err(scope);
            }
        }
        for scope in scopes {
            *under_way.entry(scope).or_default() += 1;
        }
        let load = self.clone();
        Ok(Slot { load, scopes })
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
