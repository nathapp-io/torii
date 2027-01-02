//! What the providers say of the accounts' own limits, kept with the accounts so
//! that a new secret begins with nothing known.

use std::time::{Duration, SystemTime};

use std::collections::HashMap;

use super::{Pool, Standing, Taken};
use crate::quota::Limit;
use crate::store::Account;

/// How far the reset of one and the same period may move: a provider counts it
/// anew for each reply.
const SLACK: Duration = Duration::from_secs(10 * 60);
/// How many limits an account may have; none has more than a few.
const MOST: usize = 16;
/// From how many points of a hundred on a limit is spent.
const SPENT: f64 = 100.0;

/// A limit of an account that is spent.
#[derive(Clone, Debug, PartialEq)]
pub struct Full {
    /// As `Limit::name`.
    pub limit: String,
    /// `None` when it never does.
    pub resets: Option<SystemTime>,
}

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

    /// What `source` said, without the limits that have begun anew since: how
    /// full those are is not known.
    fn current(&self, source: u64, now: SystemTime) -> impl Iterator<Item = &Limit> {
        let told = (self.source == source).then_some(&self.limits);
        let limits = told.into_iter().flatten();
        limits.filter(move |one| one.resets.is_none_or(|resets| resets > now))
    }

    /// The spent limit that lasts longest, if one is spent.
    fn full(&self, source: u64, now: SystemTime) -> Option<Full> {
        let spent = self.current(source, now);
        let spent = spent.filter(|one| one.percent >= SPENT);
        let last = spent.max_by_key(|one| (one.resets.is_none(), one.resets))?;
        Some(Full {
            limit: last.name.clone(),
            resets: last.resets,
        })
    }

    /// How much of the fullest limit is used; `None` when none is known.
    fn used(&self, source: u64, now: SystemTime) -> Option<f64> {
        let percents = self.current(source, now).map(|one| one.percent);
        percents.reduce(f64::max)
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

    /// What `source` said of the limits that have not begun anew.
    pub fn quota(&self, account_id: i64, source: u64) -> Vec<Limit> {
        let now = self.clock.now();
        let cooling = self.cooling();
        let quota = cooling.get(&account_id).map(|state| &state.quota);
        let current = quota
            .into_iter()
            .flat_map(|quota| quota.current(source, now));
        current.cloned().collect()
    }

    /// The limit that `source` said is spent, if one is. Such an account is
    /// tried after all others until the limit resets or a newer number says
    /// otherwise.
    pub fn full(&self, account_id: i64, source: u64) -> Option<Full> {
        let now = self.clock.now();
        let cooling = self.cooling();
        cooling.get(&account_id)?.quota.full(source, now)
    }

    /// What is held against each of the accounts now.
    pub(super) fn standings(&self, accounts: &[Account], source: u64) -> HashMap<i64, Standing> {
        let now = self.clock.now();
        let cooling = self.cooling();
        let standing = |account: &Account| {
            let state = cooling.get(&account.id);
            let quota = state.map(|state| &state.quota);
            Standing {
                cooling: state.and_then(|state| state.until.filter(|_| state.is_cooling(now))),
                full: quota
                    .and_then(|quota| quota.full(source, now))
                    .map(|full| full.resets),
                used: quota.and_then(|quota| quota.used(source, now)),
            }
        };
        let each = accounts
            .iter()
            .map(|account| (account.id, standing(account)));
        each.collect()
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
