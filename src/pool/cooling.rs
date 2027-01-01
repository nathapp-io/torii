//! How long an account rests, and why.

use std::time::{Duration, SystemTime};

use super::doubt::Doubt;
use super::failures::Failures;

/// The first cooldown for a quota reply that names none; it then doubles.
pub(super) const QUOTA_BASE: Duration = Duration::from_secs(300);
/// No cooldown is longer, whatever the provider asks for.
pub(super) const MAX_COOLDOWN: Duration = Duration::from_secs(3600);
pub(super) const TRANSIENT_COOLDOWN: Duration = Duration::from_secs(30);

/// Why an account is resting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CoolingReason {
    Quota,
    Transient,
    /// A caller's request was refused that another account then served.
    Rejected,
    /// torii's own requests were refused.
    KeyRefused,
}

#[derive(Default)]
pub(super) struct Cooling {
    pub(super) until: Option<SystemTime>,
    /// Of the cooldown that last started.
    pub(super) reason: Option<CoolingReason>,
    /// Quota outcomes and confirmed rejections since the last success.
    pub(super) strikes: u32,
    /// Since the last success; it rests nothing.
    pub(super) failures: Option<Failures>,
    /// How often the operator has had the account start over.
    pub(super) clears: u64,
    /// How often a quota reply has begun or prolonged a rest.
    pub(super) quotas: u64,
    /// Since the last good answer.
    pub(super) doubt: Option<Doubt>,
    /// When the key was last checked.
    pub(super) checked: Option<SystemTime>,
    /// When a caller last got a good answer.
    pub(super) answered: Option<SystemTime>,
}

/// An account as it was when a request took its secret. What the request learns
/// says nothing about the account once that has been cleared, and its success
/// nothing about a quota reply that came later.
#[derive(Clone, Copy)]
pub struct Taken {
    pub id: i64,
    pub(super) clears: u64,
    pub(super) quotas: u64,
}

impl Cooling {
    pub(super) fn is_cooling(&self, now: SystemTime) -> bool {
        self.until.is_some_and(|until| until > now)
    }

    /// No cooldown and no backoff; what was taken before still tells apart.
    pub(super) fn end(&mut self) {
        *self = Cooling {
            clears: self.clears,
            quotas: self.quotas,
            checked: self.checked,
            answered: self.answered,
            ..Cooling::default()
        };
    }

    /// Never shortens a cooldown already running, nor renames it.
    pub(super) fn cool(&mut self, now: SystemTime, wait: Duration, reason: CoolingReason) {
        if !self.is_cooling(now) {
            self.reason = Some(reason);
        }
        self.until = self.until.max(Some(now + wait));
    }

    /// Cools for `wait`, else for the backoff. An account already cooling is
    /// left alone: requests already in flight must not double the cooldown.
    pub(super) fn strike(
        &mut self,
        now: SystemTime,
        wait: Option<Duration>,
        reason: CoolingReason,
    ) {
        if self.is_cooling(now) {
            return;
        }
        let backoff = QUOTA_BASE.saturating_mul(2_u32.saturating_pow(self.strikes));
        self.cool(now, wait.unwrap_or(backoff).min(MAX_COOLDOWN), reason);
        self.strikes = self.strikes.saturating_add(1);
    }

    /// Rests the account for a quota reply. While it rests already, the reply
    /// counts only if it names a later end, which is the provider's own word,
    /// or if the rest is the short one after an error.
    pub(super) fn quota(&mut self, now: SystemTime, retry_after: Option<Duration>) {
        let after_error = self.reason == Some(CoolingReason::Transient);
        if self.is_cooling(now) && !after_error {
            let until = retry_after.map(|wait| now + wait.min(MAX_COOLDOWN));
            if until <= self.until {
                return;
            }
            self.until = until;
        } else {
            // Of an error's rest only the end is kept, if it is later.
            let until = self.until;
            self.until = None;
            self.strike(now, retry_after, CoolingReason::Quota);
            self.until = self.until.max(until);
        }
        self.reason = Some(CoolingReason::Quota);
        self.quotas += 1;
    }

    /// Whether the account rests for a quota reply that came after `taken`.
    pub(super) fn is_spent_since(&self, taken: Taken, now: SystemTime) -> bool {
        let quota = self.reason == Some(CoolingReason::Quota);
        quota && self.is_cooling(now) && self.quotas != taken.quotas
    }
}
