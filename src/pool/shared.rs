//! The bindings of a database that other instances share, and the writes this
//! instance has begun that have not ended. A reply does not wait for its write:
//! it is made in the background, and `bound` answers with the account being
//! written until it has ended.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::watch;

use super::SessionKey;
use crate::store::{SharedSessions, StoreError, log_unbound};

const MAX_PENDING: usize = 1024;
const MAX_QUEUED_PER_SESSION: usize = 64;
/// How often an instance deletes the rows that have expired.
const CLEAN_EVERY: Duration = Duration::from_secs(60);

/// One write of one conversation, as the `bind` call that asked for it gave it.
struct Write {
    /// The number this instance gave the write, in the order they were begun.
    seq: u64,
    /// What the request read, which the row must still name for this write to
    /// count.
    read: Option<i64>,
    account_id: i64,
    /// The time the `bind` call read the clock at, which the write is stamped
    /// with however late it runs.
    now: SystemTime,
}

/// The writes of one conversation, one at a time and in the order they came.
/// A conversation has a slot while it has a write that has not ended.
struct Slot {
    /// The account the conversation is being bound to.
    account_id: i64,
    queued: VecDeque<Write>,
}

struct State {
    slots: HashMap<(String, SessionKey), Slot>,
    /// The number the next write this instance begins is given.
    next: u64,
    /// The writes this instance has begun and that have not ended, by number.
    outstanding: BTreeSet<u64>,
    /// When this instance last deleted the rows that had expired.
    cleaned: Option<SystemTime>,
    warned: Option<std::time::Instant>,
}

pub(super) struct Shared {
    sessions: SharedSessions,
    state: Mutex<State>,
    /// The length of the prefix of writes that has ended, for `settled`.
    ended: watch::Sender<u64>,
}

impl Shared {
    pub(super) fn new(sessions: SharedSessions) -> Shared {
        let (ended, _) = watch::channel(0);
        Shared {
            sessions,
            state: Mutex::new(State {
                slots: HashMap::new(),
                next: 0,
                outstanding: BTreeSet::new(),
                cleaned: None,
                warned: None,
            }),
            ended,
        }
    }

    /// The account the conversation is bound to: the one being written, if this
    /// instance has a write of it that has not ended.
    pub(super) async fn bound(
        &self,
        provider: &str,
        session: &SessionKey,
        now: SystemTime,
    ) -> Result<Option<i64>, StoreError> {
        let key = (provider.to_string(), *session);
        if let Some(account_id) = self.state().slots.get(&key).map(|slot| slot.account_id) {
            return Ok(Some(account_id));
        }
        self.sessions.bound(provider, session.digest(), now).await
    }

    /// Takes the write, which runs in the background, and remembers the account
    /// it is for until it has ended.
    pub(super) fn bind(
        self: &Arc<Self>,
        provider: &str,
        session: &SessionKey,
        read: Option<i64>,
        account_id: i64,
        now: SystemTime,
    ) {
        let key = (provider.to_string(), *session);
        let alone = {
            let mut state = self.state();
            // Affinity is best effort. Drop the newest write before assigning
            // a sequence number, so settled() only waits for accepted work.
            if state.outstanding.len() >= MAX_PENDING
                || state
                    .slots
                    .get(&key)
                    .is_some_and(|slot| slot.queued.len() >= MAX_QUEUED_PER_SESSION)
            {
                if state
                    .warned
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
                {
                    state.warned = Some(std::time::Instant::now());
                    drop(state);
                    tracing::warn!("session binding queue full, skipping new bindings");
                }
                return;
            }
            let seq = state.next;
            state.next += 1;
            state.outstanding.insert(seq);
            let write = Write {
                seq,
                read,
                account_id,
                now,
            };
            // A slot is there only while a task of this conversation runs, so
            // whatever is already under way writes first. The account the slot
            // names is that of the write under way, which a queued binding does
            // not change.
            match state.slots.entry(key.clone()) {
                Entry::Occupied(mut slot) => {
                    slot.get_mut().queued.push_back(write);
                    false
                }
                Entry::Vacant(empty) => {
                    let mut queued = VecDeque::new();
                    queued.push_back(write);
                    empty.insert(Slot { account_id, queued });
                    true
                }
            }
        };
        if alone {
            tokio::spawn(Arc::clone(self).write_all(key));
        }
    }

    /// The live rows of every instance, by account.
    pub(super) async fn counts(&self, now: SystemTime) -> Result<HashMap<i64, u64>, StoreError> {
        self.sessions.counts(now).await
    }

    /// Waits until every write this instance has begun has ended; false when
    /// `within` ran out first. A write that began later and ended sooner does
    /// not stand for one that was already under way.
    pub(super) async fn settled(&self, within: Duration) -> bool {
        let mut ended = self.ended.subscribe();
        // The writes begun before this call are the ones numbered below this.
        let through = self.state().next;
        if *ended.borrow() >= through {
            return true;
        }
        let all = ended.wait_for(|ended| *ended >= through);
        matches!(tokio::time::timeout(within, all).await, Ok(Ok(_)))
    }

    /// Writes the conversations of `key` one after the other, and forgets the
    /// account being written once there is nothing left to write.
    async fn write_all(self: Arc<Self>, key: (String, SessionKey)) {
        let mut next = Self::take(&mut self.state(), &key);
        while let Some((write, clean)) = next {
            if clean {
                self.clean(key.0.as_str(), write.now).await;
            }
            let wrote = self
                .sessions
                .bind(
                    &key.0,
                    key.1.digest(),
                    write.read,
                    write.account_id,
                    write.now,
                )
                .await;
            if let Err(error) = wrote {
                log_unbound(&key.0, &error);
            }
            // Counted and forgotten in one step: neither `bound` nor `settled`
            // sees a write that has ended as one still under way. `ended` is
            // the length of the prefix of writes that have all ended, so a
            // write that ends ahead of an older one is not counted yet.
            let mut state = self.state();
            state.outstanding.remove(&write.seq);
            let through = state.outstanding.first().copied().unwrap_or(state.next);
            self.ended
                .send_modify(|ended| *ended = (*ended).max(through));
            next = Self::take(&mut state, &key);
        }
    }

    /// The next write of the conversation, and whether the rows that have
    /// expired are deleted with it. `None` once there is none, and the
    /// conversation is forgotten with it. The write taken is the one the
    /// conversation is bound to from here on.
    fn take(state: &mut State, key: &(String, SessionKey)) -> Option<(Write, bool)> {
        let slot = state.slots.get_mut(key)?;
        let Some(write) = slot.queued.pop_front() else {
            state.slots.remove(key);
            return None;
        };
        slot.account_id = write.account_id;
        let due = state.cleaned.is_none_or(|at| {
            write
                .now
                .duration_since(at)
                .is_ok_and(|since| since >= CLEAN_EVERY)
        });
        if due {
            state.cleaned = Some(write.now);
        }
        Some((write, due))
    }

    /// Deletes the rows that have expired: a write of its own, and no request
    /// waits for it.
    async fn clean(&self, provider: &str, now: SystemTime) {
        if let Err(error) = self.sessions.expired(now).await {
            log_unbound(provider, &error);
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Nothing that holds it can leave a write half counted.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::session_key;
    use crate::testdb::TestDb;

    #[tokio::test]
    async fn regression_binding_backlog_is_bounded_and_settles() {
        let db = TestDb::temporary().await;
        if !db.is_postgres() {
            return;
        }
        let store = db.store().await;
        let shared = Arc::new(Shared::new(store.shared_sessions().unwrap()));
        let held = db.hold_writes("sessions").await;
        let now = SystemTime::now();
        let mut headers = axum::http::HeaderMap::new();
        // No await until the backlog is measured on this single-thread runtime.
        for i in 0..1100 {
            headers.insert("x-session-id", i.to_string().parse().unwrap());
            let key = session_key(&headers).unwrap();
            for _ in 0..if i == 0 { 100 } else { 1 } {
                shared.bind("p", &key, None, 1, now);
            }
        }
        let (pending, longest) = {
            let state = shared.state();
            (
                state.outstanding.len(),
                state.slots.values().map(|s| s.queued.len()).max().unwrap(),
            )
        };
        held.release().await;
        assert!(longest <= 64, "{longest}");
        assert!(pending <= 1024, "{pending}");
        assert!(shared.settled(Duration::from_secs(20)).await);
    }
}
