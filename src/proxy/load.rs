//! What the requests under way take: a place each, and memory for the bodies
//! that are kept for another attempt and the replies whose
//! usage is read. Counted in memory, for this instance.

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
    bodies: Memory,
    replies: Memory,
}

/// What is taken for one purpose, over all requests.
#[derive(Default)]
struct Memory {
    bytes: AtomicU64,
    /// Of them, those of each key that has a share. One with none is left out.
    of_keys: Mutex<HashMap<i64, OfKey>>,
    /// When the log was last told that there is no more.
    said: Mutex<Option<Instant>>,
}

#[derive(Default)]
struct OfKey {
    bytes: u64,
    /// One of its replies found no memory, and half of its share is not free
    /// again yet.
    short: bool,
}

impl Memory {
    fn of_keys(&self) -> MutexGuard<'_, HashMap<i64, OfKey>> {
        self.of_keys.lock().unwrap_or_else(PoisonError::into_inner)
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
        self.of(Purpose::Body, budget, None)
    }

    /// The same for a reply to a key whose usage is to be read. Those to one key
    /// get at most `share` bytes: it may take them as slowly as it likes.
    pub fn for_reply(self: &Arc<Self>, key: i64, budget: u64, share: u64) -> Kept {
        self.of(Purpose::Reply, budget, Some((key, share)))
    }

    fn of(self: &Arc<Self>, purpose: Purpose, budget: u64, share: Option<(i64, u64)>) -> Kept {
        Kept {
            load: self.clone(),
            purpose,
            budget,
            share,
            bytes: 0,
            refused: false,
        }
    }

    /// Whether a reply to this key found no memory while others to it held some,
    /// and they have not given back enough.
    pub fn is_short(&self, key: i64) -> bool {
        self.replies.of_keys().get(&key).is_some_and(|of| of.short)
    }

    pub fn body_bytes(&self) -> u64 {
        self.bodies.bytes.load(Ordering::SeqCst)
    }

    pub fn reply_bytes(&self) -> u64 {
        self.replies.bytes.load(Ordering::SeqCst)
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

#[derive(Clone, Copy)]
enum Purpose {
    Body,
    Reply,
}

/// The memory a body or a reply takes, given back when this is dropped.
pub struct Kept {
    load: Arc<Load>,
    purpose: Purpose,
    budget: u64,
    /// The key it is for, and the most that all of that key may take.
    share: Option<(i64, u64)>,
    bytes: u64,
    /// It asked for more than there was.
    refused: bool,
}

impl Kept {
    /// Takes `more` bytes, or none and says so when they are not to be had.
    pub fn grow(&mut self, more: u64) -> bool {
        let took = self.take(more);
        self.refused |= !took;
        if took {
            self.bytes += more;
        } else if self.memory().is_news(Instant::now()) {
            match (self.purpose, self.share) {
                (Purpose::Reply, Some((key, _))) => tracing::warn!(
                    key,
                    "a large reply finds no memory for reading its usage, which is not known: \
                     those to its key take their share, or those to all keys half of \
                     `load.body_memory_mb`"
                ),
                _ => tracing::warn!(
                    "request bodies take all of `load.body_memory_mb`; further ones are sent to \
                     one account, with no retry"
                ),
            }
        }
        took
    }

    fn take(&self, more: u64) -> bool {
        let up_to =
            |most: u64| move |taken: u64| taken.checked_add(more).filter(|sum| *sum <= most);
        let memory = self.memory();
        let take = || {
            let (set, get) = (Ordering::SeqCst, Ordering::SeqCst);
            memory
                .bytes
                .try_update(set, get, up_to(self.budget))
                .is_ok()
        };
        let Some((key, share)) = self.share else {
            return take();
        };
        let mut of_keys = memory.of_keys();
        let taken = of_keys.get(&key).map_or(0, |of| of.bytes);
        let took = up_to(share)(taken).is_some() && take();
        if took {
            of_keys.entry(key).or_default().bytes += more;
        } else if let Some(of) = of_keys.get_mut(&key) {
            of.short = true;
        }
        took
    }

    fn memory(&self) -> &Memory {
        match self.purpose {
            Purpose::Body => &self.load.bodies,
            Purpose::Reply => &self.load.replies,
        }
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.release();
    }
}

impl Kept {
    /// Give back the current reply buffer before reading the next event.
    pub(crate) fn release(&mut self) {
        let refused = std::mem::take(&mut self.refused);
        if self.bytes == 0 {
            return;
        }
        let memory = self.memory();
        memory.bytes.fetch_sub(self.bytes, Ordering::SeqCst);
        if let Some((key, share)) = self.share {
            let mut of_keys = memory.of_keys();
            if let Some(of) = of_keys.get_mut(&key) {
                of.bytes -= self.bytes;
                // What a refused one gives back was there when it was refused.
                of.short &= refused || of.bytes > share / 2;
                if of.bytes == 0 {
                    of_keys.remove(&key);
                }
            }
        }
        self.bytes = 0;
    }
}

#[cfg(test)]
mod tests;
