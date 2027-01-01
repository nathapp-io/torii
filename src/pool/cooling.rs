//! How long an account rests, and why.

use std::time::{Duration, SystemTime};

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
    Rejected,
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
}

/// An account as it was when a request took its secret. What the request learns
/// says nothing about the account once that has been cleared.
#[derive(Clone, Copy)]
pub struct Taken {
    pub id: i64,
    pub(super) clears: u64,
}

impl Cooling {
    pub(super) fn is_cooling(&self, now: SystemTime) -> bool {
        self.until.is_some_and(|until| until > now)
    }

    /// No cooldown and no backoff; what was taken before still tells apart.
    pub(super) fn end(&mut self) {
        *self = Cooling {
            clears: self.clears,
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
}
