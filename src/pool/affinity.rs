//! Which account last answered each conversation, so it can be asked first: the
//! provider's prompt cache belongs to an account. Kept in memory only.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use axum::http::header::HeaderMap;
use sha2::{Digest, Sha256};

use crate::store::LIFETIME;

/// The headers that name a conversation, the preferred one first.
const SESSION_HEADERS: [&str; 7] = [
    "x-opencode-session",
    "x-session-affinity",
    "x-session-id",
    "session_id",
    "x-claude-code-session-id",
    "session-id",
    "x-client-request-id",
];
const MAX_VALUE_BYTES: usize = 256;
const SWEEP_EVERY: Duration = Duration::from_secs(60);
pub(super) const MAX_ENTRIES: usize = 10_000;

/// A caller's conversation, held only as a hash of the id it sent. Deliberately
/// not `Debug`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionKey([u8; 32]);

impl SessionKey {
    /// The SHA-256 of the value the caller sent: what the database keeps in
    /// place of the id itself.
    pub(crate) fn digest(&self) -> &[u8; 32] {
        &self.0
    }
}

/// The first session header that is present and not empty. There is no session
/// if its value is longer than 256 bytes or is not visible ASCII.
pub fn session_key(headers: &HeaderMap) -> Option<SessionKey> {
    let value = SESSION_HEADERS
        .iter()
        .filter_map(|name| headers.get(*name))
        .map(|value| value.as_bytes())
        .find(|value| !value.is_empty())?;
    let usable = value.len() <= MAX_VALUE_BYTES && value.iter().all(u8::is_ascii_graphic);
    usable.then(|| SessionKey(Sha256::digest(value).into()))
}

struct Binding {
    account_id: i64,
    used_at: SystemTime,
    /// Orders the uses, also those within one tick of the clock.
    used: u64,
}

impl Binding {
    fn is_live(&self, now: SystemTime) -> bool {
        // A clock that has gone back does not expire anything.
        let idle = now.duration_since(self.used_at).unwrap_or_default();
        idle < LIFETIME
    }
}

/// `(provider, session) -> account`, bounded, forgetting the least recently
/// used.
pub(super) struct Affinity {
    entries: HashMap<(String, SessionKey), Binding>,
    capacity: usize,
    uses: u64,
    swept_at: Option<SystemTime>,
}

impl Affinity {
    pub(super) fn new(capacity: usize) -> Affinity {
        Affinity {
            entries: HashMap::new(),
            capacity,
            uses: 0,
            swept_at: None,
        }
    }

    /// The account the session is bound to. Looking does not count as a use.
    pub(super) fn get(
        &mut self,
        provider: &str,
        session: &SessionKey,
        now: SystemTime,
    ) -> Option<i64> {
        let key = (provider.to_string(), *session);
        let binding = self.entries.get(&key)?;
        if binding.is_live(now) {
            return Some(binding.account_id);
        }
        self.entries.remove(&key);
        None
    }

    pub(super) fn bind(
        &mut self,
        provider: &str,
        session: &SessionKey,
        account_id: i64,
        now: SystemTime,
    ) {
        let due = self.swept_at.is_none_or(|at| {
            now.duration_since(at)
                .is_ok_and(|since| since >= SWEEP_EVERY)
        });
        if due {
            self.sweep(now);
        }
        let key = (provider.to_string(), *session);
        if self.entries.len() >= self.capacity && !self.entries.contains_key(&key) {
            self.evict();
        }
        self.uses += 1;
        let binding = Binding {
            account_id,
            used_at: now,
            used: self.uses,
        };
        self.entries.insert(key, binding);
    }

    /// The number of live sessions bound to each account that has any.
    pub(super) fn counts(&mut self, now: SystemTime) -> HashMap<i64, u64> {
        self.sweep(now);
        let mut counts = HashMap::new();
        for binding in self.entries.values() {
            *counts.entry(binding.account_id).or_default() += 1;
        }
        counts
    }

    fn sweep(&mut self, now: SystemTime) {
        self.entries.retain(|_, binding| binding.is_live(now));
        self.swept_at = Some(now);
    }

    /// Drops the least recently used entry.
    fn evict(&mut self) {
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, binding)| binding.used)
            .map(|(key, _)| key.clone());
        if let Some(key) = oldest {
            self.entries.remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use axum::http::header::HeaderValue;

    use super::*;

    fn key(id: &'static str) -> SessionKey {
        let mut headers = HeaderMap::new();
        headers.insert("x-session-id", HeaderValue::from_static(id));
        session_key(&headers).unwrap()
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn a_session_key_is_the_sha_256_of_the_value() {
        let expected: [u8; 32] = Sha256::digest(b"abc").into();

        assert!(key("abc") == SessionKey(expected));
        assert!(session_key(&HeaderMap::new()).is_none());
    }

    #[test]
    fn affinity_table_is_bounded_and_evicts_least_recently_used() {
        let mut table = Affinity::new(2);
        table.bind("p", &key("a"), 1, at(0));
        table.bind("p", &key("b"), 2, at(0));
        // `a` is used again, so `b` is now the oldest.
        table.bind("p", &key("a"), 1, at(0));

        table.bind("p", &key("c"), 3, at(0));

        assert_eq!(table.entries.len(), 2);
        assert_eq!(table.get("p", &key("a"), at(0)), Some(1));
        assert_eq!(table.get("p", &key("b"), at(0)), None);
        assert_eq!(table.get("p", &key("c"), at(0)), Some(3));
    }

    #[test]
    fn rebinding_in_a_full_table_evicts_nothing() {
        let mut table = Affinity::new(2);
        table.bind("p", &key("a"), 1, at(0));
        table.bind("p", &key("b"), 2, at(0));

        table.bind("p", &key("b"), 3, at(0));

        assert_eq!(table.counts(at(0)), HashMap::from([(1, 1), (3, 1)]));
    }

    #[test]
    fn each_provider_has_its_own_bindings() {
        let mut table = Affinity::new(MAX_ENTRIES);
        table.bind("p", &key("a"), 1, at(0));

        assert_eq!(table.get("q", &key("a"), at(0)), None);
    }

    #[test]
    fn expired_entries_are_dropped_when_touched_and_by_the_sweep() {
        let mut table = Affinity::new(MAX_ENTRIES);
        table.bind("p", &key("a"), 1, at(0));
        table.bind("p", &key("b"), 1, at(0));

        assert_eq!(table.get("p", &key("a"), at(3599)), Some(1));
        assert_eq!(table.get("p", &key("a"), at(3600)), None);
        assert_eq!(table.entries.len(), 1);
        table.bind("p", &key("c"), 2, at(3600));
        assert_eq!(table.entries.len(), 1);
    }
}
