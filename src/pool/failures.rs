//! What an account's requests came to since its last good answer. It decides
//! nothing about which account is used: a refused key rests no account, as the
//! request may be at fault, but the operator wants to know of many.

use std::time::{Duration, SystemTime};

/// Failures further apart than this are not one trouble.
const APART: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Failures {
    pub count: u64,
    first: SystemTime,
    last: SystemTime,
}

impl Failures {
    /// Those of `before`, if it goes on, and one more.
    pub(super) fn one_more(before: Option<Failures>, now: SystemTime) -> Failures {
        match before.filter(|before| before.goes_on(now)) {
            Some(before) => Failures {
                count: before.count.saturating_add(1),
                last: now,
                ..before
            },
            None => Failures {
                count: 1,
                first: now,
                last: now,
            },
        }
    }

    pub(super) fn goes_on(&self, now: SystemTime) -> bool {
        now.duration_since(self.last).is_ok_and(|ago| ago <= APART)
    }

    /// From the first to the last.
    pub fn span(&self) -> Duration {
        self.last.duration_since(self.first).unwrap_or_default()
    }
}
