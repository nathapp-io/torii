//! Which providers and accounts need the operator now.

use std::time::Duration;

use super::Alert;
use super::watch::{Kind, Problem, Seen};
use crate::AppState;
use crate::admin::{self, AccountInfo, ApiError};
use crate::attention::{self, OfProvider};
use crate::calendar::{brief, parse_rfc3339, rfc3339};

/// How long a provider has no working account before that is told.
const PROVIDER_AFTER: Duration = Duration::from_secs(2 * 60);
/// The same for an account beside a working one.
const ACCOUNT_AFTER: Duration = Duration::from_secs(10 * 60);
/// How many requests have to fail without a good answer between them, as one or
/// two may be at fault themselves.
const FAILURES: u64 = 3;

pub(super) async fn look(state: &AppState) -> Result<Seen, ApiError> {
    let accounts = admin::accounts(state).await?;
    let now = rfc3339(state.clock.now());
    let mut seen = Seen::of(Kind::Accounts, Vec::new());
    for of in attention::by_provider(&accounts, &state.config.providers) {
        let told_for_all = provider(state, &of, &now, &mut seen);
        for one in &of.accounts {
            account(state, one, &now, told_for_all, &mut seen);
            seen.problems.extend(quotas(state, one, &now));
        }
    }
    Ok(seen)
}

/// What of an account matters here.
enum Health {
    /// The operator disabled it.
    Off,
    /// It has answered since it last rested or failed.
    Well,
    /// It looks well, but may fail again at its next request.
    Unproven,
    Bad(Bad),
}

struct Bad {
    form: &'static str,
    words: String,
    /// Whether it has lasted already, or will by itself.
    lasts: bool,
}

const DISABLED: &str = "disabled";

/// `after` is how long nothing has to have worked.
fn health(state: &AppState, account: &AccountInfo, now: &str, after: Duration) -> Health {
    let failures = state.pool.failures(account.id);
    let clock = state.clock.now();
    let failures = failures.filter(|some| some.count >= FAILURES && some.lasted(clock) >= after);
    // A full one is only tried last: it is as well as its requests say, and its
    // limit was told of when it was nearly spent; see `quotas`.
    let full = account.state == "full";
    if !full && attention::stopped_by_itself(account) {
        let form = match account.state.as_str() {
            "disabled" => DISABLED,
            "unreadable" => "unreadable",
            _ => "fails",
        };
        return Health::Bad(Bad {
            form,
            words: attention::words(account, now),
            lasts: form == DISABLED || failures.is_some(),
        });
    }
    match failures {
        _ if account.state != "active" && !full => Health::Off,
        Some(failures) => Health::Bad(Bad {
            form: "fails",
            words: format!(
                "{} requests failed since its last good answer",
                failures.count
            ),
            lasts: true,
        }),
        None if state.pool.is_proven(account.id) => Health::Well,
        None => Health::Unproven,
    }
}

/// Returns whether the provider is out of use, so that its accounts are not
/// told of one by one.
fn provider(state: &AppState, of: &OfProvider, now: &str, seen: &mut Seen) -> bool {
    let name = of.provider;
    let id = format!("provider:{name}");
    let (mut well, mut unproven, mut bad) = (false, false, Vec::new());
    for one in &of.accounts {
        match health(state, one, now, PROVIDER_AFTER) {
            Health::Off => {}
            Health::Well => well = true,
            Health::Unproven => unproven = true,
            Health::Bad(how) => bad.push((one, how)),
        }
    }
    if well {
        let text = format!("Provider {name} works again.");
        let alert = Alert::new("provider_ready", text).of_provider(name);
        seen.well.insert(id, alert);
        return false;
    }
    if unproven {
        seen.unproven.insert(id);
        return false;
    }
    // The operator disabled them all, and knows.
    if bad.is_empty() {
        return false;
    }
    let each = bad
        .iter()
        .map(|(one, how)| format!(" Account {}: {}.", one.name, how.words));
    let text = format!(
        "Provider {name} has no working account, so its requests may fail.{}",
        each.collect::<String>()
    );
    // A single one that is disabled is told of at once, which says it all.
    let said = bad.len() == 1 && bad[0].1.form == DISABLED;
    let lasts = bad.iter().all(|(_, how)| how.lasts);
    seen.problems.push(Problem {
        id,
        after: if lasts {
            Duration::ZERO
        } else {
            PROVIDER_AFTER
        },
        quiet: said,
        until: None,
        form: "not_ready",
        alert: Alert::new("provider_not_ready", text).of_provider(name),
    });
    true
}

/// The account's own limits that are nearly full, each told of once until it
/// resets. That the account then stops working is told by the others.
fn quotas(state: &AppState, one: &AccountInfo, now: &str) -> Vec<Problem> {
    let percent = state.config.alerts.limit_percent;
    let near = one.quota.iter();
    let near = near.filter(|limit| one.enabled && limit.percent >= percent);
    near.filter_map(|limit| {
        let period = state.pool.quota_period(one.id, &limit.limit)?;
        let resets = match &limit.resets {
            Some(resets) => format!("It resets {}", brief(resets, now)),
            None => "It never resets".to_string(),
        };
        let text = format!(
            "Account {} of {} has used {}% of its {} limit. {}.",
            one.name, one.provider, limit.percent, limit.limit, resets
        );
        let alert = Alert::new("quota_near", text).of_provider(&one.provider);
        Some(Problem {
            // The next period, and one of a new secret, is another problem.
            id: format!("quota:{}:{}:{period:?}", one.id, limit.limit),
            after: Duration::ZERO,
            quiet: false,
            until: limit.resets.as_deref().and_then(parse_rfc3339),
            form: "",
            alert: Alert {
                account: Some(one.name.clone()),
                ..alert
            },
        })
    })
    .collect()
}

fn account(state: &AppState, one: &AccountInfo, now: &str, told_for_all: bool, seen: &mut Seen) {
    let id = format!("account:{}", one.id);
    let name = format!("Account {} of {}", one.name, one.provider);
    let alert = |event, text| {
        let alert = Alert::new(event, text).of_provider(&one.provider);
        Alert {
            account: Some(one.name.clone()),
            ..alert
        }
    };
    match health(state, one, now, ACCOUNT_AFTER) {
        Health::Off => {}
        Health::Well => {
            let text = format!("{name} works again.");
            seen.well.insert(id, alert("account_ready", text));
        }
        Health::Unproven => {
            seen.unproven.insert(id);
        }
        Health::Bad(Bad { form, words, lasts }) => seen.problems.push(Problem {
            id,
            after: if lasts { Duration::ZERO } else { ACCOUNT_AFTER },
            quiet: told_for_all && form != DISABLED,
            until: None,
            form,
            alert: alert(
                "account_not_ready",
                format!("{name} is not working. {words}."),
            ),
        }),
    }
}
