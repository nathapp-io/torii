//! Who is signed in to one opening of the port, and the one-time codes and
//! form tokens handed out for it. All of it is in memory only.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::clock::Clock;

const CODE_LIFE: Duration = Duration::from_secs(2 * 60);
const UNUSED_LIFE: Duration = Duration::from_secs(60 * 60);
const SESSION_LIFE: Duration = Duration::from_secs(12 * 60 * 60);
/// A clock may be corrected by this much and end nothing.
const STEP_BACK: Duration = Duration::from_secs(60);
const CODES: usize = 16;
const SESSIONS: usize = 32;
/// Waiting form tokens of one session.
const TOKENS: usize = 256;
/// Notices that wait for one session's next page.
const NOTICES: usize = 8;

/// What is kept of a secret, and what it is looked up by.
type Hash = [u8; 32];

pub(crate) struct Sessions {
    clock: Arc<dyn Clock>,
    held: Mutex<Held>,
}

/// The oldest is first in each.
#[derive(Default)]
struct Held {
    /// The port that took these is closed or has moved.
    ended: bool,
    codes: VecDeque<(Hash, SystemTime)>,
    sessions: VecDeque<Entry>,
    made: u64,
}

struct Entry {
    id: u64,
    path: Hash,
    secret: Hash,
    started: SystemTime,
    used: SystemTime,
    tokens: VecDeque<Hash>,
    /// Words for the next page; never a key or other secret.
    notices: VecDeque<String>,
}

/// What a browser is given when it signs in. Deliberately not `Debug`.
pub(crate) struct NewSession {
    pub path: String,
    pub secret: String,
}

/// A session that was found. It may have ended since.
#[derive(Clone, Copy)]
pub(crate) struct Session {
    id: u64,
}

impl Sessions {
    pub fn new(clock: Arc<dyn Clock>) -> Sessions {
        Sessions {
            clock,
            held: Mutex::default(),
        }
    }

    /// A code that signs in once.
    pub fn new_code(&self) -> String {
        let code = random();
        let (mut held, now) = self.held();
        push(&mut held.codes, (hash(&code), now), CODES);
        code
    }

    pub fn sign_in(&self, code: &str) -> Option<NewSession> {
        let (path, secret) = (random(), random());
        let code = hash(code);
        let (mut held, now) = self.held();
        if held.ended {
            return None;
        }
        let at = held.codes.iter().position(|(found, _)| *found == code)?;
        held.codes.remove(at)?;
        held.made += 1;
        let entry = Entry {
            id: held.made,
            path: hash(&path),
            secret: hash(&secret),
            started: now,
            used: now,
            tokens: VecDeque::new(),
            notices: VecDeque::new(),
        };
        push(&mut held.sessions, entry, SESSIONS);
        Some(NewSession { path, secret })
    }

    /// The session of `path`, if one of `secrets` is its own. Finding it is a
    /// use of it.
    pub fn find(&self, path: &str, secrets: &[&str]) -> Option<Session> {
        let path = hash(path);
        let secrets: Vec<Hash> = secrets.iter().map(|secret| hash(secret)).collect();
        let (mut held, now) = self.held();
        let mut sessions = held.sessions.iter_mut();
        let entry = sessions.find(|entry| entry.path == path)?;
        if !secrets.contains(&entry.secret) {
            return None;
        }
        entry.used = now;
        Some(Session { id: entry.id })
    }

    pub fn sign_out(&self, session: &Session) {
        let (mut held, _) = self.held();
        held.sessions.retain(|entry| entry.id != session.id);
    }

    /// A token for one form of this session.
    pub fn form_token(&self, session: &Session) -> String {
        let token = random();
        let (mut held, _) = self.held();
        if let Some(entry) = held.sessions.iter_mut().find(|e| e.id == session.id) {
            push(&mut entry.tokens, hash(&token), TOKENS);
        }
        token
    }

    /// True once for each token of this session.
    pub fn use_token(&self, session: &Session, token: &str) -> bool {
        let token = hash(token);
        let (mut held, _) = self.held();
        let Some(entry) = held.sessions.iter_mut().find(|e| e.id == session.id) else {
            return false;
        };
        let at = entry.tokens.iter().position(|found| *found == token);
        at.and_then(|at| entry.tokens.remove(at)).is_some()
    }

    /// Keeps `texts` for this session's next page, the latest of them.
    pub fn notice(&self, session: &Session, texts: Vec<String>) {
        let (mut held, _) = self.held();
        if let Some(entry) = held.sessions.iter_mut().find(|e| e.id == session.id) {
            for text in texts {
                push(&mut entry.notices, text, NOTICES);
            }
        }
    }

    /// What waits to be shown, which is then forgotten.
    pub fn take_notices(&self, session: &Session) -> Vec<String> {
        let (mut held, _) = self.held();
        let entry = held.sessions.iter_mut().find(|e| e.id == session.id);
        entry.map_or_else(Vec::new, |entry| entry.notices.drain(..).collect())
    }

    /// Ends every session and code for good, also for requests under way.
    pub fn end(&self) {
        let (mut held, _) = self.held();
        *held = Held {
            ended: true,
            ..Held::default()
        };
    }

    /// What is held, without what has run out, and the time it is as of.
    fn held(&self) -> (MutexGuard<'_, Held>, SystemTime) {
        // Nothing that holds the lock can leave it half changed.
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now();
        // A clock that was set back far ends them too: their age is unknown.
        let younger = |than: Duration, since: SystemTime| match now.duration_since(since) {
            Ok(age) => age < than,
            Err(ahead) => ahead.duration() <= STEP_BACK,
        };
        held.codes.retain(|(_, made)| younger(CODE_LIFE, *made));
        held.sessions.retain(|entry| {
            younger(UNUSED_LIFE, entry.used) && younger(SESSION_LIFE, entry.started)
        });
        (held, now)
    }
}

/// Adds `item`, and drops the oldest when there would be more than `most`.
fn push<T>(queue: &mut VecDeque<T>, item: T, most: usize) {
    if queue.len() >= most {
        queue.pop_front();
    }
    queue.push_back(item);
}

/// 32 bytes from the system's generator.
fn random() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

fn hash(secret: &str) -> Hash {
    Sha256::digest(secret.as_bytes()).into()
}

#[cfg(test)]
mod tests;
