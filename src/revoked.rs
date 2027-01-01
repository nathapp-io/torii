//! Taking an account out of use once its key is refused. A caller can have any
//! key refused with a bad request, so only requests of torii's own count.

use std::hash::{DefaultHasher, Hash, Hasher};

use axum::http::StatusCode;

use crate::AppState;
use crate::admin::{Probed, Verdict, probe, probe_made_up, probe_without_key};
use crate::auth::KeyHeader;
use crate::config::{AuthStyle, ProviderConfig};
use crate::pool::Doubt;
use crate::store::{Account, StoreError, log_unrecorded};

const REFUSED_KEY: &str =
    "the provider refused its key; give it a new one with `torii account replace`";
/// How many refused checks in a row are no accident.
const ENOUGH: u32 = 3;

/// What a check says about the key.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Says {
    Works,
    Refused {
        unauthorized: bool,
    },
    /// A made-up key got a good answer in the same header: the provider does
    /// not look there, or not at what is there.
    Unread,
    Nothing,
}

impl Says {
    fn of(status: Option<StatusCode>) -> Says {
        match status.map(|status| (status, Verdict::of(status))) {
            Some((_, Verdict::Works)) => Says::Works,
            Some((status, Verdict::Refused)) => Says::Refused {
                unauthorized: status == StatusCode::UNAUTHORIZED,
            },
            _ => Says::Nothing,
        }
    }

    /// Of a key that got a good answer in a header, by what a made-up one got.
    fn beside(made_up: Option<StatusCode>) -> Says {
        match made_up {
            Some(status) if status.is_success() => Says::Unread,
            // Of these the key is not the cause.
            Some(
                StatusCode::PAYMENT_REQUIRED
                | StatusCode::REQUEST_TIMEOUT
                | StatusCode::TOO_MANY_REQUESTS,
            ) => Says::Nothing,
            Some(status) if status.is_client_error() => Says::Works,
            _ => Says::Nothing,
        }
    }

    /// Of a key that was tried in one header and then in another.
    fn and(self, other: Says) -> Says {
        match (self, other) {
            (Says::Works, _) | (_, Says::Works) => Says::Works,
            (Says::Unread, says) | (says, Says::Unread) => says,
            (Says::Refused { unauthorized: one }, Says::Refused { unauthorized: two }) => {
                Says::Refused {
                    unauthorized: one && two,
                }
            }
            _ => Says::Nothing,
        }
    }
}

/// Tries the account's key, and draws the conclusion.
pub(crate) async fn check(state: AppState, provider: String, account_id: i64) {
    let Some(provider) = state.config.providers.get(&provider) else {
        return;
    };
    if let Err(error) = judge(&state, provider, account_id).await {
        // The next check tries again.
        log_unrecorded(&provider.id, &error);
    }
}

async fn judge(
    state: &AppState,
    provider: &ProviderConfig,
    account_id: i64,
) -> Result<(), StoreError> {
    let accounts = enabled(state, provider).await?;
    let Some(account) = accounts.iter().find(|one| one.id == account_id) else {
        return Ok(());
    };
    let Some((says, probed)) = ask(state, provider, account).await else {
        return Ok(());
    };
    let Probed { taken, sealed, .. } = probed;
    if !still_asked_for(state, provider) {
        return Ok(());
    }
    let unauthorized = match says {
        Says::Works => {
            state.pool.key_works(taken);
            return Ok(());
        }
        Says::Refused { unauthorized } => unauthorized,
        Says::Unread | Says::Nothing => return Ok(()),
    };
    let doubt = state.pool.key_refused(taken, unauthorized, place(provider));
    let Some(doubt) = doubt.filter(|doubt| doubt.refused >= ENOUGH) else {
        return Ok(());
    };
    if !unauthorized {
        // A key can be good for models and not for this path.
        state.pool.rest_refused(taken);
        return Ok(());
    }
    if doubt.unauthorized < ENOUGH || !another_works(state, provider, account_id, &doubt).await? {
        return Ok(());
    }
    // The operator may have enabled it meanwhile.
    if !state.pool.unchanged(taken) {
        return Ok(());
    }
    let store = &state.store;
    let disabled = store.disable_enabled_account_holding(account_id, &sealed, REFUSED_KEY);
    // Not if the operator was faster, whose reason then stays.
    if disabled.await? {
        tracing::error!(account_id, reason = REFUSED_KEY, "disabled the account");
        state.pool.clear(account_id);
    }
    Ok(())
}

/// Whether the config in use now would have the key checked in the same way.
fn still_asked_for(state: &AppState, provider: &ProviderConfig) -> bool {
    let config = state.config_now();
    let now = config.providers.get(&provider.id);
    now.is_some_and(|now| now.disable_revoked && place(now) == place(provider))
}

/// Where and how a check sends the key, as a number to compare.
fn place(provider: &ProviderConfig) -> u64 {
    let mut hasher = DefaultHasher::new();
    (&provider.base_url, &provider.auth, &provider.test_path).hash(&mut hasher);
    hasher.finish()
}

/// Sends the key, and where the provider's header is not known sends it in each
/// until it works: a good key is refused in the wrong one. A good answer counts
/// only where a made-up key gets none, as the path may be open to anybody.
/// Beside such an answer a refusal counts only if the path is open: otherwise
/// the provider may take any key in one header, and refuse the others for want
/// of it. `None` when the key cannot be sent.
async fn ask(
    state: &AppState,
    provider: &ProviderConfig,
    account: &Account,
) -> Option<(Says, Probed)> {
    let headers: &[Option<KeyHeader>] = match provider.auth {
        AuthStyle::Mirror => &[
            Some(KeyHeader::Bearer),
            Some(KeyHeader::XApiKey),
            Some(KeyHeader::XGoogApiKey),
        ],
        _ => &[None],
    };
    let mut asked: Option<(Says, Probed)> = None;
    let mut unread = false;
    for used in headers {
        let probed = probe(state, provider, account, *used).await.ok()?;
        let says = match (Says::of(probed.status), used) {
            (Says::Works, Some(used)) => Says::beside(probe_made_up(state, provider, *used).await),
            (says, _) => says,
        };
        unread |= says == Says::Unread;
        asked = Some(match asked {
            None => (says, probed),
            // With what was taken first: a change in between then shows.
            Some((before, first)) => (before.and(says), first),
        });
        if says == Says::Works {
            break;
        }
    }
    let (mut says, probed) = asked?;
    if unread && matches!(says, Says::Refused { .. }) {
        let open = probe_without_key(state, provider).await;
        if !open.is_some_and(|status| status.is_success()) {
            says = Says::Nothing;
        }
    }
    Some((says, probed))
}

/// Whether another account has served since the doubt began. If none has, the
/// provider may be refusing everybody, and with no other account a caller is
/// better served by the provider's own reply.
async fn another_works(
    state: &AppState,
    provider: &ProviderConfig,
    account_id: i64,
    doubt: &Doubt,
) -> Result<bool, StoreError> {
    let accounts = enabled(state, provider).await?;
    let mut others = accounts.iter().filter(|one| one.id != account_id);
    Ok(others.any(|one| state.pool.answered_since(one.id, doubt.since)))
}

async fn enabled(state: &AppState, provider: &ProviderConfig) -> Result<Vec<Account>, StoreError> {
    let mut accounts = state.store.list_accounts(Some(&provider.id)).await?;
    accounts.retain(|account| account.enabled);
    Ok(accounts)
}

#[cfg(test)]
mod tests;
