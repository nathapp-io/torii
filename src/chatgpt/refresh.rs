//! Refreshing a sign-in's tokens before they end. There is one refresh per
//! account in an instance at a time, and one across instances through a claim
//! in the database. A refresh runs in a task of its own, so a caller who leaves
//! does not end it.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::{Notify, watch};

use super::tokens::ChatGptTokens;
use crate::AppState;
use crate::pool::Taken;
use crate::store::Account;

/// Tokens with no more life than this are refreshed before they are used.
const MIN_LIFE_SECS: i64 = 5 * 60;
/// How long a claim gives one holder the right to refresh.
const CLAIM_FOR: Duration = Duration::from_secs(90);
/// How often a refresh whose claim another instance has looks again.
const WAIT_STEP: Duration = Duration::from_millis(250);
/// How often a write of new tokens that failed is tried again.
const WRITE_STEP: Duration = Duration::from_secs(1);
/// How long no other refresh of a secret is tried after one failed for now.
const NO_RETRY_FOR: Duration = Duration::from_secs(30);
/// How many times a request judges an account's tokens anew.
const MAX_REJUDGED: u32 = 2;

const UNOPENED_SECRET: &str = "stored secret could not be opened";
const UNUSABLE_TOKENS: &str = "stored sign-in is not usable";
const ENDED: &str = "the sign-in has ended; run `torii account login`";

/// What a request does with an account's tokens.
pub(crate) enum Pick {
    /// Send these, read from this sealed secret.
    Use(ChatGptTokens, Vec<u8>, Taken),
    /// Go on to the next account.
    Next,
    /// The tokens ran out and could not be renewed for now: the account rests
    /// and the next one is tried.
    Rest,
}

/// How a refresh ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// New tokens are stored.
    Renewed,
    /// The secret changed, or the account was disabled; the issuer was not
    /// asked, or what it gave was dropped.
    Over,
    /// The issuer refuses for good.
    Ended,
    /// Nothing is known to be wrong with the sign-in.
    FailedForNow,
}

/// The longest a refresh waits, by the time of the machine and not by `Clock`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waits {
    /// How long it looks for the end of another instance's refresh before it
    /// gives up for now.
    pub peer: Duration,
    /// How long a write is tried before it is given up, and new tokens dropped.
    pub write: Duration,
}

impl Default for Waits {
    fn default() -> Waits {
        Waits {
            peer: Duration::from_secs(30),
            write: Duration::from_secs(30),
        }
    }
}

/// What an instance remembers about its refreshes.
#[derive(Default)]
pub struct Refreshes {
    /// Set by tests only.
    waits: OnceLock<Waits>,
    running: Mutex<HashMap<i64, Running>>,
    /// The exact sealed secrets the issuer refused for good in this process.
    ended: Mutex<HashSet<(i64, Vec<u8>)>>,
    /// Per account, the sealed secret a refresh failed for now from, and when
    /// by `Clock`: no other refresh of it is tried for a while.
    failed: Mutex<HashMap<i64, (Vec<u8>, SystemTime)>>,
    /// Per account, the sealed secret whose fence outlasted a whole wait.
    /// Whoever set it has most likely ended, so no request waits for it again
    /// until it is seen to be gone.
    abandoned: Mutex<HashMap<i64, Vec<u8>>>,
    /// Whether the end of `serve` has begun, and how many refreshes may have a
    /// fence that they have not tried to remove yet. One lock for both, so a
    /// refresh either is counted before a stop or sees it.
    asking: Mutex<Asked>,
    asked: Notify,
}

#[derive(Default)]
struct Asked {
    stopping: bool,
    count: usize,
}

struct Running {
    /// The sealed secret it started from.
    from: Vec<u8>,
    done: watch::Receiver<Option<Outcome>>,
}

impl Refreshes {
    /// For tests, which cannot wait as long as a gateway does.
    pub fn wait_at_most(&self, waits: Waits) {
        // Set once: a second call is a mistake in the test.
        assert!(self.waits.set(waits).is_ok(), "the waits are set already");
    }

    fn waits(&self) -> Waits {
        self.waits.get().copied().unwrap_or_default()
    }

    fn running(&self) -> MutexGuard<'_, HashMap<i64, Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn failures(&self) -> MutexGuard<'_, HashMap<i64, (Vec<u8>, SystemTime)>> {
        self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a refresh of this secret failed for now less than 30 seconds ago.
    pub(crate) fn held_back(&self, id: i64, from: &[u8], now: SystemTime) -> bool {
        let failures = self.failures();
        failures.get(&id).is_some_and(|(secret, at)| {
            secret == from
                && now
                    .duration_since(*at)
                    .is_ok_and(|since| since < NO_RETRY_FOR)
        })
    }

    /// Remembers in this instance that the issuer refused this secret for good,
    /// for when the database cannot record it.
    pub(crate) fn note_ended(&self, id: i64, from: &[u8]) {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((id, from.to_vec()));
    }

    /// Whether this instance knows the secret was refused for good.
    pub(crate) fn locally_ended(&self, id: i64, from: &[u8]) -> bool {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&(id, from.to_vec()))
    }

    /// Whether a refresh of the account is under way in this instance.
    pub(crate) fn is_running(&self, id: i64) -> bool {
        self.running().contains_key(&id)
    }

    fn abandoned(&self) -> MutexGuard<'_, HashMap<i64, Vec<u8>>> {
        self.abandoned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Remembers that the fence of this secret was waited for in vain.
    fn note_abandoned(&self, id: i64, from: &[u8]) {
        self.abandoned().insert(id, from.to_vec());
    }

    /// The account has no fence now: a later one is waited for.
    fn forget_abandoned(&self, id: i64) {
        self.abandoned().remove(&id);
    }

    fn is_abandoned(&self, id: i64, from: &[u8]) -> bool {
        self.abandoned()
            .get(&id)
            .is_some_and(|secret| secret == from)
    }

    /// From now on no refresh asks the issuer.
    pub fn stop(&self) {
        self.asked().stopping = true;
    }

    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asking.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a refresh that is about to set its fence and ask the issuer;
    /// `None` once a stop has begun.
    fn begin_asking(&self) -> Option<Asking<'_>> {
        let mut asked = self.asked();
        if asked.stopping {
            return None;
        }
        asked.count += 1;
        Some(Asking(self))
    }

    /// Waits for the refreshes that have asked the issuer to store what they
    /// got and remove their fence, for at most `within`. False when some have
    /// not.
    pub async fn settled(&self, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let notified = self.asked.notified();
            if self.asked().count == 0 {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.asked().count == 0;
            }
        }
    }
}

/// Counts a refresh from before its fence until it is dropped.
struct Asking<'a>(&'a Refreshes);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.asked().count -= 1;
        self.0.asked.notify_waiters();
    }
}

/// Forgets the running refresh, also when its task panics.
struct Forget<'a> {
    refreshes: &'a Refreshes,
    id: i64,
    /// Cleared once the entry has been removed in the normal way, so that a
    /// later reservation of the same id is never erased.
    armed: bool,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.refreshes.running().remove(&self.id);
        }
    }
}

/// Whether the tokens have more than five minutes of life at `now`.
pub fn fresh(tokens: &ChatGptTokens, now: SystemTime) -> bool {
    tokens.expires_at.saturating_sub(seconds(now)) > MIN_LIFE_SECS
}

pub(crate) fn seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

mod selection;
pub(crate) use selection::{selected, tokens_for};

/// Refreshes the account's tokens, or joins the refresh under way from the
/// same secret. A refresh from another secret is waited for, and is `Over`.
/// Joining, the hold after a failure and starting are one step under one lock.
pub async fn refresh(
    state: &AppState,
    account: &Account,
    from: &[u8],
    tokens: ChatGptTokens,
) -> Outcome {
    let id = account.id;
    let refreshes = &state.chatgpt.refreshes;
    let (done, joined) = {
        let mut running = refreshes.running();
        match running.get(&id) {
            Some(other) => (other.done.clone(), other.from == from),
            None if refreshes.held_back(id, from, state.clock.now()) => {
                return Outcome::FailedForNow;
            }
            None => {
                let (send, done) = watch::channel(None);
                let from = from.to_vec();
                running.insert(
                    id,
                    Running {
                        from: from.clone(),
                        done: done.clone(),
                    },
                );
                let (state, account) = (state.clone(), account.clone());
                tokio::spawn(async move {
                    let mut guard = Forget {
                        refreshes: &state.chatgpt.refreshes,
                        id,
                        armed: true,
                    };
                    let outcome = run(&state, &account, &from, tokens).await;
                    // The hold is published before the entry goes, under the
                    // lock that decides who starts a refresh.
                    {
                        let mut running = guard.refreshes.running();
                        if outcome == Outcome::FailedForNow {
                            let at = state.clock.now();
                            guard.refreshes.failures().insert(id, (from.clone(), at));
                        }
                        running.remove(&id);
                        guard.armed = false;
                    }
                    drop(guard);
                    // Nobody may be waiting any more.
                    let _ = send.send(Some(outcome));
                });
                (done, true)
            }
        }
    };
    let outcome = finished(done).await;
    if joined { outcome } else { Outcome::Over }
}

async fn finished(mut done: watch::Receiver<Option<Outcome>>) -> Outcome {
    match done.wait_for(Option::is_some).await {
        Ok(outcome) => outcome.unwrap_or(Outcome::FailedForNow),
        // The task ended without a word.
        Err(_) => Outcome::FailedForNow,
    }
}

mod steps;
use steps::run;

#[cfg(test)]
mod tests;
