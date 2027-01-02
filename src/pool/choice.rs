//! The order in which a provider's accounts are tried.

use std::collections::HashMap;
use std::time::SystemTime;

use super::Pool;
use crate::store::Account;

/// How much emptier another account has to be, in points of a hundred, before
/// new conversations go to it: those of one account share a prompt cache.
const MARGIN: f64 = 10.0;

/// How a provider's accounts are chosen.
#[derive(Clone, Copy, Debug)]
pub struct Choice {
    /// Where the accounts' own limits are asked for, as
    /// `ProviderConfig::quota_source` has it.
    pub source: u64,
    /// Whether a request that is bound to no account goes to the emptiest one.
    pub emptiest: bool,
}

/// What is held against an account at one moment.
pub(super) struct Standing {
    /// When its rest ends, if it rests.
    pub cooling: Option<SystemTime>,
    /// When its spent limit resets, which may be never, if one is spent.
    pub full: Option<Option<SystemTime>>,
    /// How much of its fullest limit is used, if that is known.
    pub used: Option<f64>,
}

impl Standing {
    fn is_ready(&self) -> bool {
        self.cooling.is_none() && self.full.is_none()
    }

    /// Ready ones first, then the resting, the soonest to end first, then the
    /// full, the soonest to reset first. A full one will be refused, and a
    /// resting one may not be.
    fn place(&self) -> (u8, bool, Option<SystemTime>) {
        match (self.full, self.cooling) {
            (Some(resets), _) => (2, resets.is_none(), resets),
            (None, Some(until)) => (1, false, Some(until)),
            (None, None) => (0, false, None),
        }
    }
}

impl Pool {
    /// Puts `accounts` in the order to try them and returns how many of them are
    /// ready, which are the first ones.
    pub(super) fn order(&self, provider: &str, choice: Choice, accounts: &mut [Account]) -> usize {
        let standings = self.standings(accounts, choice.source);
        // The sort keeps the order set among equals.
        accounts.sort_by_cached_key(|account| standings[&account.id].place());
        let ready = accounts
            .iter()
            .take_while(|account| standings[&account.id].is_ready())
            .count();
        if choice.emptiest {
            self.emptiest_first(provider, &mut accounts[..ready], &standings);
        }
        ready
    }

    /// Puts the preferred account first and the others by how full they are.
    /// One of which nothing is known counts as empty: it may have no limit, its
    /// limits may have begun anew, or it has to be tried for its numbers to come.
    fn emptiest_first(
        &self,
        provider: &str,
        ready: &mut [Account],
        standings: &HashMap<i64, Standing>,
    ) {
        let used = |account: &Account| standings[&account.id].used.unwrap_or_default();
        // The first of equal ones, so the order set decides.
        let emptiest = ready
            .iter()
            .min_by(|one, other| used(one).total_cmp(&used(other)));
        let Some(emptiest) = emptiest else {
            return;
        };
        let mut preferred = self.preferred();
        let kept = preferred.get(provider).and_then(|id| {
            let kept = ready.iter().find(|account| account.id == *id)?;
            (used(kept) - used(emptiest) < MARGIN).then_some(kept.id)
        });
        let first = kept.unwrap_or(emptiest.id);
        preferred.insert(provider.to_string(), first);
        drop(preferred);
        ready.sort_by(|one, other| {
            let after = |account: &Account| account.id != first;
            let by_first = after(one).cmp(&after(other));
            by_first.then(used(one).total_cmp(&used(other)))
        });
    }
}
