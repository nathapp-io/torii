//! The steps of one refresh: claim, look again, fence, ask, store, release.

use std::time::Instant;

use super::{CLAIM_FOR, ENDED, Outcome, WAIT_STEP, WRITE_STEP, millis};
use crate::AppState;
use crate::chatgpt::issuer::{Issuer, Refresh};
use crate::chatgpt::tokens::ChatGptTokens;
use crate::store::{Account, StoreError};

/// The steps of one refresh: claim, look again, fence, ask, store, release.
pub(super) async fn run(
    state: &AppState,
    account: &Account,
    from: &[u8],
    tokens: ChatGptTokens,
) -> Outcome {
    let id = account.id;
    let holder = format!("{:032x}", rand::random::<u128>());
    if let Some(outcome) = claim(state, id, from, &holder).await {
        return outcome;
    }
    // Kept until the fence is removed, or that has failed: a stop waits for it.
    let asking = state.chatgpt.refreshes.begin_asking();
    let outcome = match asking {
        Some(_) => claimed(state, account, from, &holder, &tokens).await,
        None => Outcome::FailedForNow,
    };
    if outcome == Outcome::Ended {
        state.chatgpt.refreshes.note_ended(id, from);
        let marked = mark_ended(state, id, from).await;
        let disabled = disable(state, id, from).await;
        if !marked || !disabled {
            // The pre-issuer fence stays even across a crash or claim expiry.
            // Keep reconciling while alive; never release unresolved refusal.
            let (state, from) = (state.clone(), from.to_vec());
            tokio::spawn(async move {
                reconcile(state, id, from, marked, disabled).await;
            });
            return outcome;
        }
    }
    if let Err(error) = state.store.release_refresh(id, &holder).await {
        tracing::warn!(account_id = id, %error, "cannot release the refresh claim");
        // Fenced exchanges do not expire, even when their result was stored
        // successfully. Retain the holder for reconciliation after recovery.
        // A later sign-in or claim wins: release is conditional on this holder.
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(WRITE_STEP).await;
                if state.store.release_refresh(id, &holder).await.is_ok() {
                    return;
                }
            }
        });
    }
    outcome
}

/// Records the refusal for every instance, trying again for a while.
async fn mark_ended(state: &AppState, id: i64, from: &[u8]) -> bool {
    let deadline = Instant::now() + state.chatgpt.refreshes.waits().write;
    loop {
        match state.store.mark_refresh_ended(id, from).await {
            Ok(()) => return true,
            Err(error) => {
                if Instant::now() + WRITE_STEP > deadline {
                    tracing::error!(account_id = id, %error, "cannot record the ended sign-in");
                    return false;
                }
                tokio::time::sleep(WRITE_STEP).await;
            }
        }
    }
}

/// Disables the ended account, trying again for a while. A secret that changed
/// meanwhile keeps its account enabled. False when it was given up.
async fn disable(state: &AppState, id: i64, from: &[u8]) -> bool {
    let deadline = Instant::now() + state.chatgpt.refreshes.waits().write;
    loop {
        match state.store.disable_account_holding(id, from, ENDED).await {
            Ok(()) => return true,
            Err(error) => {
                if Instant::now() + WRITE_STEP > deadline {
                    tracing::error!(account_id = id, %error, "cannot disable the ended sign-in");
                    return false;
                }
                tracing::warn!(account_id = id, %error, "cannot disable the ended sign-in yet");
                tokio::time::sleep(WRITE_STEP).await;
            }
        }
    }
}

/// Finishes writes that outlived the caller's retry windows. Conditional
/// writes make a replacement sign-in win even after a long outage.
async fn reconcile(state: AppState, id: i64, from: Vec<u8>, mut marked: bool, mut disabled: bool) {
    loop {
        tokio::time::sleep(WRITE_STEP).await;
        if !marked {
            marked = state.store.mark_refresh_ended(id, &from).await.is_ok();
        }
        if !disabled {
            disabled = state
                .store
                .disable_account_holding(id, &from, ENDED)
                .await
                .is_ok();
        }
        if marked && disabled {
            return;
        }
    }
}

/// Takes the claim, waiting while another instance has it. `None` once it is
/// taken; else how the refresh ended.
async fn claim(state: &AppState, id: i64, from: &[u8], holder: &str) -> Option<Outcome> {
    let deadline = Instant::now() + state.chatgpt.refreshes.waits().peer;
    loop {
        let now = millis(state.clock.now());
        let until = now.saturating_add(CLAIM_FOR.as_millis() as i64);
        match state.store.claim_refresh(id, holder, now, until).await {
            Ok(true) => return None,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(account_id = id, %error, "cannot claim the refresh");
                return Some(Outcome::FailedForNow);
            }
        }
        if let Some(outcome) = changed(state, id, from).await {
            return Some(outcome);
        }
        let refreshes = &state.chatgpt.refreshes;
        if refreshes.is_abandoned(id, from) {
            return Some(Outcome::FailedForNow);
        }
        if Instant::now() >= deadline {
            // Forgotten by `changed` where it is an ordinary claim, which runs
            // out by itself.
            refreshes.note_abandoned(id, from);
            tracing::warn!(account_id = id, "another instance kept the refresh claim");
            return Some(Outcome::FailedForNow);
        }
        tokio::time::sleep(WAIT_STEP).await;
    }
}

/// `Over` when the secret is no longer `from` or the account is disabled,
/// failed for now when that cannot be read, else `None`.
async fn changed(state: &AppState, id: i64, from: &[u8]) -> Option<Outcome> {
    if state.chatgpt.refreshes.locally_ended(id, from) {
        return Some(Outcome::Ended);
    }
    match state.store.account_state(id).await {
        // While a peer holds the pre-issuer fence, wait for its result rather
        // than forwarding or giving up immediately. Claim expiry is not proof
        // that the issuer exchange was safe to repeat.
        Ok(Some((true, secret, fenced))) if secret == from => {
            if !fenced {
                state.chatgpt.refreshes.forget_abandoned(id);
            }
            None
        }
        Ok(_) => Some(Outcome::Over),
        Err(error) => {
            tracing::warn!(account_id = id, %error, "cannot read the account to refresh");
            Some(Outcome::FailedForNow)
        }
    }
}

/// The steps with the claim in hand.
async fn claimed(
    state: &AppState,
    account: &Account,
    from: &[u8],
    holder: &str,
    tokens: &ChatGptTokens,
) -> Outcome {
    let id = account.id;
    if let Some(outcome) = changed(state, id, from).await {
        return outcome;
    }
    let client_id = state.config.chatgpt.client_id.as_str();
    match state
        .store
        .fence_refresh(id, holder, from, millis(state.clock.now()))
        .await
    {
        Ok(true) => {}
        Ok(false) => return Outcome::Over,
        Err(error) => {
            tracing::warn!(account_id = id, %error, "cannot fence the issuer exchange");
            return Outcome::FailedForNow;
        }
    }
    let issuer = Issuer {
        http: &state.http,
        base: &state.config.chatgpt.issuer,
        client_id,
    };
    match issuer.refresh(tokens, &*state.clock).await {
        Refresh::Renewed(new) => keep(state, account, from, &new).await,
        Refresh::Ended => {
            tracing::warn!(account_id = id, "the issuer refused the refresh");
            Outcome::Ended
        }
        Refresh::Failed => {
            tracing::warn!(account_id = id, "the refresh failed for now");
            Outcome::FailedForNow
        }
    }
}

/// Stores the new tokens in place of `from`, trying again for a while.
async fn keep(state: &AppState, account: &Account, from: &[u8], new: &ChatGptTokens) -> Outcome {
    let id = account.id;
    let sealed = state.master.seal(account, &new.to_json());
    let check = state.master_check.as_deref();
    let deadline = Instant::now() + state.chatgpt.refreshes.waits().write;
    loop {
        // Marked before the write can be read, as for any secret written.
        state.pool.note_replaced(id);
        match state.store.refreshed(id, from, &sealed, check).await {
            Ok(true) => {
                tracing::info!(account_id = id, "refreshed the sign-in");
                return Outcome::Renewed;
            }
            // A new sign-in, or a reset, came first and stays.
            Ok(false) => return Outcome::Over,
            Err(StoreError::MasterKeyChanged) => {
                let error = StoreError::MasterKeyChanged;
                tracing::error!(account_id = id, %error, "dropping the refreshed sign-in");
                return Outcome::FailedForNow;
            }
            Err(error) => {
                if Instant::now() + WRITE_STEP > deadline {
                    tracing::error!(account_id = id, %error, "dropping the refreshed sign-in");
                    return Outcome::FailedForNow;
                }
                tracing::warn!(account_id = id, %error, "cannot store the refreshed sign-in yet");
                tokio::time::sleep(WRITE_STEP).await;
            }
        }
    }
}
