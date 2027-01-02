//! Asking the providers that say at an address of their own how full the limits
//! of an account are. No caller waits for it, and what comes of it changes no
//! account.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use super::opencode;
use crate::AppState;
use crate::admin::{NoAnswer, fetch};
use crate::config::ProviderConfig;
use crate::live::Live;
use crate::store::Account;

const ASK_EVERY: Duration = Duration::from_secs(5 * 60);

/// The accounts for which there was no answer the last time.
#[derive(Default)]
pub struct Asking {
    failing: HashSet<i64>,
}

impl Asking {
    /// Asks for every enabled account whose provider has a `quota_path`, one
    /// after another.
    pub async fn round(&mut self, state: &AppState) {
        let mut asked = HashSet::new();
        for provider in state.config.providers.values() {
            let Some(path) = &provider.quota_path else {
                continue;
            };
            // The store has logged why, and the next round tries again.
            let Ok(accounts) = state.store.list_accounts(Some(&provider.id)).await else {
                return;
            };
            for account in accounts.iter().filter(|account| account.enabled) {
                // The ones before it may have taken a while.
                if !is_enabled(state, account).await {
                    continue;
                }
                asked.insert(account.id);
                let answer = ask(state, provider, account, path).await;
                self.log(&provider.id, account.id, answer.err());
            }
        }
        self.failing.retain(|id| asked.contains(id));
    }

    /// A line when it begins to fail and one when it works again.
    fn log(&mut self, provider: &str, account_id: i64, failed: Option<Failed>) {
        match failed {
            Some(why) if self.failing.insert(account_id) => {
                tracing::warn!(provider, account_id, ?why, "the quota could not be read");
            }
            None if self.failing.remove(&account_id) => {
                tracing::info!(provider, account_id, "the quota can be read again");
            }
            _ => {}
        }
    }
}

/// Whether the account is still there and enabled.
async fn is_enabled(state: &AppState, account: &Account) -> bool {
    let now = state.store.list_accounts(Some(&account.provider)).await;
    now.is_ok_and(|now| now.iter().any(|one| one.id == account.id && one.enabled))
}

/// It holds nothing of a reply but its status.
#[derive(Debug)]
#[allow(dead_code)] // what is in it is for the log
enum Failed {
    NoAnswer(NoAnswer),
    NotUnderstood,
}

async fn ask(
    state: &AppState,
    provider: &ProviderConfig,
    account: &Account,
    path: &str,
) -> Result<(), Failed> {
    let answer = fetch(state, provider, account, path).await;
    let (body, taken) = answer.map_err(Failed::NoAnswer)?;
    let limits = opencode(&body, state.clock.now());
    let limits = limits.filter(|limits| !limits.is_empty());
    let limits = limits.ok_or(Failed::NotUnderstood)?;
    let source = provider.quota_source();
    state.pool.note_quota(taken, source, limits);
    Ok(())
}

/// Asks at once and then every 5 minutes, by the config in use then, until it is
/// dropped.
pub(crate) async fn keep_asking(state: AppState, live: Arc<Live>) {
    let mut asking = Asking::default();
    loop {
        asking.round(&state.arriving(&live)).await;
        tokio::time::sleep(ASK_EVERY).await;
    }
}
