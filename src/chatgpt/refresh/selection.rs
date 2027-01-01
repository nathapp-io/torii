//! Selecting the exact usable secret and its pool generation.

use super::{
    MAX_REJUDGED, Outcome, Pick, UNOPENED_SECRET, UNUSABLE_TOKENS, fresh, refresh, seconds,
};
use crate::AppState;
use crate::chatgpt::tokens::ChatGptTokens;
use crate::config::ProviderConfig;
use crate::pool::Taken;
use crate::store::{Account, StoreError};

/// The tokens a request is to send on the `chatgpt` account whose secret was
/// read as `sealed`, refreshed first when they are near their end. `None` when
/// the request is to go on to the next account.
pub(crate) async fn tokens_for(
    state: &AppState,
    provider: &ProviderConfig,
    account: &Account,
    mut sealed: Vec<u8>,
    mut taken: Taken,
) -> Result<Pick, StoreError> {
    let mut rejudged = 0;
    loop {
        let Ok(secret) = state.master.open(account, &sealed) else {
            tracing::error!(
                account_id = account.id,
                reason = UNOPENED_SECRET,
                "skipping the account"
            );
            return Ok(Pick::Next);
        };
        let Some(tokens) = ChatGptTokens::from_json(&secret) else {
            // Not disabled: a new sign-in may renew what is stored.
            tracing::error!(
                account_id = account.id,
                reason = UNUSABLE_TOKENS,
                "skipping the account"
            );
            return Ok(Pick::Next);
        };
        if state.chatgpt.refreshes.locally_ended(account.id, &sealed) {
            return Ok(Pick::Next);
        }
        if fresh(&tokens, state.clock.now()) {
            // A refusal recorded by any instance forbids sending the tokens.
            let selected = selected(state, account.id).await?;
            // Selection can wait across a reload and replacement sign-in.
            // Check after the read, just as on the post-refresh path.
            if state.secret_is_for_elsewhere(provider, account) {
                return Ok(Pick::Next);
            }
            return match selected {
                Some((true, current, _)) if current == sealed => {
                    Ok(Pick::Use(tokens, sealed, taken))
                }
                Some((true, current, generation)) if rejudged < MAX_REJUDGED => {
                    rejudged += 1;
                    sealed = current;
                    taken = generation;
                    continue;
                }
                _ => Ok(Pick::Next),
            };
        }
        let held = state
            .chatgpt
            .refreshes
            .held_back(account.id, &sealed, state.clock.now());
        let outcome = if held {
            Outcome::FailedForNow
        } else {
            refresh(state, account, &sealed, tokens.clone()).await
        };
        // What is stored wins, whatever the refresh did: a new sign-in too.
        let selected = state.pool.taken(account.id);
        let Some((enabled, stored)) = stored(state, account.id).await? else {
            return Ok(Pick::Next);
        };
        if !enabled || stored.is_empty() {
            return Ok(Pick::Next);
        }
        if state.secret_is_for_elsewhere(provider, account) {
            return Ok(Pick::Next);
        }
        // `Over` with the same secret: another refresh, from an older secret,
        // was running.
        if stored != sealed || outcome == Outcome::Over {
            rejudged += 1;
            if rejudged > MAX_REJUDGED {
                return Ok(failed_for_now(state, account, stored, selected));
            }
            sealed = stored;
            taken = selected;
            continue;
        }
        if outcome == Outcome::FailedForNow {
            return Ok(failed_for_now(state, account, stored, selected));
        }
        // Ended: the account is disabled, and the next one is tried.
        return Ok(Pick::Next);
    }
}

/// Tokens that have not expired are used as they are; expired ones rest the
/// account.
fn failed_for_now(state: &AppState, account: &Account, sealed: Vec<u8>, taken: Taken) -> Pick {
    if state.chatgpt.refreshes.locally_ended(account.id, &sealed) {
        return Pick::Next;
    }
    let tokens = state
        .master
        .open(account, &sealed)
        .ok()
        .and_then(|secret| ChatGptTokens::from_json(&secret));
    match tokens {
        Some(tokens) if tokens.expires_at > seconds(state.clock.now()) => {
            Pick::Use(tokens, sealed, taken)
        }
        Some(_) => Pick::Rest,
        None => Pick::Next,
    }
}

/// Whether the account is enabled, and its sealed secret; `None` when it is
/// gone.
pub(crate) async fn stored(
    state: &AppState,
    id: i64,
) -> Result<Option<(bool, Vec<u8>)>, StoreError> {
    // One read, so the pair is one that existed. A refused secret counts as
    // disabled until a new sign-in comes.
    let found = state.store.account_state(id).await?;
    Ok(found.map(|(enabled, secret, fenced)| {
        let usable = enabled && !fenced && !state.chatgpt.refreshes.locally_ended(id, &secret);
        (usable, secret)
    }))
}

/// Reads a credential snapshot with the generation captured before that read.
/// A fenced exchange is waited for, then *both* are read anew. Waiting and the
/// read cannot be separate: a refresh may fence the account in between them.
pub(crate) async fn selected(
    state: &AppState,
    id: i64,
) -> Result<Option<(bool, Vec<u8>, Taken)>, StoreError> {
    let deadline = tokio::time::Instant::now() + state.chatgpt.refreshes.waits().peer;
    loop {
        let taken = state.pool.taken(id);
        let Some((enabled, secret, fenced)) = state.store.account_state(id).await? else {
            return Ok(None);
        };
        if !fenced {
            state.chatgpt.refreshes.forget_abandoned(id);
        }
        let ended = state.chatgpt.refreshes.locally_ended(id, &secret);
        if !enabled || !fenced || ended {
            return Ok(Some((enabled && !fenced && !ended, secret, taken)));
        }
        let done = state
            .chatgpt
            .refreshes
            .running()
            .get(&id)
            .filter(|running| running.from == secret)
            .map(|running| running.done.clone());
        if let Some(done) = done {
            super::finished(done).await;
        } else {
            let refreshes = &state.chatgpt.refreshes;
            if refreshes.is_abandoned(id, &secret) {
                return Ok(Some((false, secret, taken)));
            }
            if tokio::time::Instant::now() >= deadline {
                refreshes.note_abandoned(id, &secret);
                return Ok(Some((false, secret, taken)));
            }
            tokio::time::sleep(super::WAIT_STEP).await;
        }
    }
}
