//! What an account's requests came to since its last good answer. It decides
//! nothing about which account is used: a refused key rests no account, as the
//! request may be at fault, but the operator wants to know of many.

use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Failures {
    pub count: u64,
    first: SystemTime,
}

impl Failures {
    /// Those of `before` and one more.
    pub(super) fn one_more(before: Option<Failures>, now: SystemTime) -> Failures {
        // A clock that was set back must not hide them.
        let first = before.map_or(now, |before| before.first.min(now));
        Failures {
            count: before.map_or(0, |before| before.count).saturating_add(1),
            first,
        }
    }

    /// How long ago the first one was: nothing has worked since.
    pub fn lasted(&self, now: SystemTime) -> Duration {
        now.duration_since(self.first).unwrap_or_default()
    }
}
