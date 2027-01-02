//! What the providers say of the accounts' own limits, kept with the accounts so
//! that a new secret begins with nothing known.

use std::time::{Duration, SystemTime};

use super::{Pool, Taken};
use crate::quota::Limit;

/// How far the reset of one and the same period may move: a provider counts it
/// anew for each reply.
const SLACK: Duration = Duration::from_secs(10 * 60);
/// How many limits an account may have; none has more than a few.
const MOST: usize = 16;

/// What is known of one account.
#[derive(Default)]
pub(super) struct Quota {
    /// Where it was asked for, as `ProviderConfig::quota_source` has it.
    source: u64,
    limits: Vec<Limit>,
    /// By the name of a limit, the reset that was first named for the period it
    /// is in.
    periods: Vec<(String, Option<SystemTime>)>,
}

/// Tells one period of a limit from the next, and from one of another secret or
/// of another address.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Period {
    pub clears: u64,
    pub source: u64,
    pub resets: Option<SystemTime>,
}

fn is_near(one: Option<SystemTime>, other: Option<SystemTime>) -> bool {
    let (Some(one), Some(other)) = (one, other) else {
        return one == other;
    };
    let apart = one.duration_since(other);
    apart.unwrap_or_else(|error| error.duration()) <= SLACK
}

impl Quota {
    fn note(&mut self, source: u64, limits: Vec<Limit>, now: SystemTime) {
        if self.source != source {
            *self = Quota {
                source,
                ..Quota::default()
            };
        }
        // One that a reply leaves out may be back in the next.
        let is_over = |resets: SystemTime| resets + SLACK <= now;
        self.periods
            .retain(|(_, resets)| !resets.is_some_and(is_over));
        for limit in &limits {
            let known = self
                .periods
                .iter()
                .position(|(name, _)| *name == limit.name);
            match known {
                Some(at) if is_near(self.periods[at].1, limit.resets) => {}
                Some(at) => self.periods[at].1 = limit.resets,
                None if self.periods.len() < MOST => {
                    self.periods.push((limit.name.clone(), limit.resets));
                }
                None => {}
            }
        }
        self.limits = limits;
    }
}

impl Pool {
    /// Notes all the limits that a request with the account's secret found, which
    /// may be none. Not when the operator has cleared the account since.
    pub fn note_quota(&self, taken: Taken, source: u64, limits: Vec<Limit>) {
        let now = self.clock.now();
        let mut cooling = self.cooling();
        let state = cooling.entry(taken.id).or_default();
        if state.clears == taken.clears {
            state.quota.note(source, limits, now);
        }
    }

    /// What `source` said, without the limits that have begun anew since: how
    /// full those are is not known.
    pub fn quota(&self, account_id: i64, source: u64) -> Vec<Limit> {
        let now = self.clock.now();
        let cooling = self.cooling();
        let quota = cooling.get(&account_id).map(|state| &state.quota);
        let limits = quota.filter(|quota| quota.source == source);
        let limits = limits.into_iter().flat_map(|quota| &quota.limits);
        let current = limits.filter(|one| one.resets.is_none_or(|resets| resets > now));
        current.cloned().collect()
    }

    /// The period that the limit of this name is in.
    pub(crate) fn quota_period(&self, account_id: i64, limit: &str) -> Option<Period> {
        let cooling = self.cooling();
        let state = cooling.get(&account_id)?;
        let mut periods = state.quota.periods.iter();
        let (_, resets) = periods.find(|(name, _)| name == limit)?;
        Some(Period {
            clears: state.clears,
            source: state.quota.source,
            resets: *resets,
        })
    }
}
