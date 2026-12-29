//! The sign-ins under way. They live in memory only: one that is lost is
//! started again by the operator, and nothing is stored before it ends.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use reqwest::Url;

use super::browser::Browser;
use super::issuer::DeviceCode;

/// How long a code is good for, from the start of its sign-in.
pub const LIFETIME: Duration = Duration::from_secs(15 * 60);
/// The most sign-ins kept; the oldest goes first.
const MAX_KEPT: usize = 16;

/// What an instance remembers about ChatGPT accounts.
#[derive(Default)]
pub struct ChatGptState {
    pub logins: Logins,
    pub refreshes: super::refresh::Refreshes,
}

/// How the operator approves a sign-in.
pub enum Way {
    /// By entering a code; the gateway polls.
    Code(DeviceCode),
    /// In a browser that comes back with the authorization.
    Browser(Browser),
}

/// A sign-in that has been started. It has no `Debug`: the code is a secret.
pub struct Login {
    pub id: String,
    pub provider: String,
    pub name: String,
    pub way: Way,
    /// The issuer and client id that started it: its codes go nowhere else.
    pub issuer: Url,
    pub client_id: String,
    /// The wait between polls the issuer last asked for.
    pub interval: Mutex<Duration>,
    ends: SystemTime,
    polling: AtomicBool,
}

/// The right to poll one sign-in; there is one at a time.
pub struct Polling(pub Arc<Login>);

impl Drop for Polling {
    fn drop(&mut self) {
        self.0.polling.store(false, Ordering::SeqCst);
    }
}

impl Login {
    pub fn begin_poll(self: &Arc<Self>) -> Option<Polling> {
        let taken = self.polling.swap(true, Ordering::SeqCst);
        (!taken).then(|| Polling(self.clone()))
    }
}

/// What a lookup finds.
pub enum Found {
    Open(Arc<Login>),
    /// It ran out, and is forgotten now.
    RunOut,
    Unknown,
}

#[derive(Default)]
pub struct Logins {
    // Oldest first.
    kept: Mutex<Vec<Arc<Login>>>,
    /// Per provider and name, held while a sign-in is installed or finished,
    /// so that the two never interleave.
    locks: Mutex<Locks>,
}

type Locks = HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>;

/// What finishing a sign-in finds.
pub enum Finish {
    Current,
    RunOut,
    Replaced,
}

impl Logins {
    fn kept(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Login>>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The right to install or finish the sign-in for this provider and name.
    pub async fn lock(&self, provider: &str, name: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            locks
                .entry((provider.to_string(), name.to_string()))
                .or_default()
                .clone()
        };
        lock.lock_owned().await
    }

    /// Ends the sign-in at `now`: whether it was still the current one and
    /// within its lifetime. Call with the lock of its provider and name.
    pub fn finish(&self, id: &str, now: SystemTime) -> Finish {
        let mut kept = self.kept();
        let Some(at) = kept.iter().position(|login| login.id == id) else {
            return Finish::Replaced;
        };
        let login = kept.remove(at);
        if now >= login.ends {
            return Finish::RunOut;
        }
        Finish::Current
    }

    /// Keeps a new sign-in, in place of one for the same provider and name, and
    /// returns its id: 128 random bits, never used twice.
    pub fn add(
        &self,
        provider: &str,
        name: &str,
        way: Way,
        issuer: (&Url, &str),
        now: SystemTime,
    ) -> String {
        let id = format!("{:032x}", rand::random::<u128>());
        let interval = match &way {
            Way::Code(code) => code.interval,
            Way::Browser(_) => Duration::ZERO,
        };
        let login = Login {
            id: id.clone(),
            provider: provider.to_string(),
            name: name.to_string(),
            way,
            issuer: issuer.0.clone(),
            client_id: issuer.1.to_string(),
            interval: Mutex::new(interval),
            ends: now + LIFETIME,
            polling: AtomicBool::new(false),
        };
        let mut kept = self.kept();
        kept.retain(|other| !(other.provider == provider && other.name == name));
        kept.push(Arc::new(login));
        while kept.len() > MAX_KEPT {
            kept.remove(0);
        }
        id
    }

    pub fn find(&self, id: &str, now: SystemTime) -> Found {
        let mut kept = self.kept();
        let Some(at) = kept.iter().position(|login| login.id == id) else {
            return Found::Unknown;
        };
        if now >= kept[at].ends {
            kept.remove(at);
            return Found::RunOut;
        }
        Found::Open(kept[at].clone())
    }

    /// Forgets the sign-in; false when it was already gone.
    pub fn end(&self, id: &str) -> bool {
        let mut kept = self.kept();
        let before = kept.len();
        kept.retain(|login| login.id != id);
        kept.len() != before
    }
}
