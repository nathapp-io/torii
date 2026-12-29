//! The provider accounts, and what each did today.

use std::collections::{BTreeMap, HashMap};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use maud::{Html as Markup, html};

use super::figures::count;
use super::layout::{Current, Listed, View, page};
use super::tables::{ACTIONS, button, link, table, text};
use crate::admin::{self, AccountInfo, NO_SECRET};
use crate::config::AuthStyle;
use crate::store::{AccountKind, Totals};
use crate::ui::App;
use crate::ui::numbers::WAIT;
use crate::ui::signed_in::SignedIn;

pub(in crate::ui) async fn list(signed: SignedIn, State(app): State<App>) -> Response {
    let listed = match Listed::read(&app).await {
        Ok(listed) => listed,
        Err(refused) => return refused,
    };
    let state = &listed.state;
    // Side by side, so that a slow database is waited for once.
    let (numbers, accounts, used) = tokio::join!(
        listed.numbers(&app),
        admin::accounts(state),
        tokio::time::timeout(WAIT, admin::used_today(state)),
    );
    let used = used.ok().and_then(Result::ok);
    let view = View::new(&signed, &listed, &numbers, Current::Accounts);
    let body = html! {
        h1 { "Accounts" }
        @match &accounts {
            Err(error) => p class="notice" { (error.message()) },
            Ok(accounts) => (providers(&view, accounts, used.as_ref())),
        }
    };
    page(&view, "Accounts", body).into_response()
}

/// A section for each provider that is configured or has accounts.
fn providers(
    view: &View,
    accounts: &[AccountInfo],
    used: Option<&HashMap<String, Totals>>,
) -> Markup {
    let configured = &view.listed.state.config.providers;
    let mut by: BTreeMap<&str, Vec<&AccountInfo>> = configured
        .keys()
        .map(|id| (id.as_str(), Vec::new()))
        .collect();
    for account in accounts {
        by.entry(&account.provider).or_default().push(account);
    }
    let none = accounts.is_empty() && configured.values().all(|config| config.built_in);
    let today = humantime::format_rfc3339_seconds(view.listed.state.clock.now()).to_string();
    html! {
        @if none {
            p class="empty" {
                "No provider is configured. Add one in config.toml and run "
                code { "torii reload" } "."
            }
        }
        p class="muted" {
            "A provider's accounts are tried in the order shown. "
            "Secrets are never entered here."
        }
        @if used.is_none() {
            p class="notice" { "Usage could not be read in time." }
        }
        @for (provider, accounts) in by {
            section {
                h2 { (provider) }
                @if accounts.is_empty() {
                    p class="empty" { "No account yet." }
                } @else {
                    (of_provider(view, provider, &accounts, used, &today))
                    @if accounts.iter().any(|account| account.state == "cooling") {
                        p class="muted" { "Enable also ends a rest." }
                    }
                }
                @if configured.get(provider).is_some_and(|config| config.auth == AuthStyle::ChatGpt) {
                    p class="command" {
                        "To add an account, sign in with "
                        code { "torii account login " (provider) " <name>" }
                    }
                } @else if configured.contains_key(provider) {
                    p class="command" {
                        "To add an account, run "
                        code { "torii account add " (provider) " <name>" }
                    }
                } @else {
                    p class="muted" { "This provider is no longer in the config." }
                }
            }
        }
    }
}

fn of_provider(
    view: &View,
    provider: &str,
    accounts: &[&AccountInfo],
    used: Option<&HashMap<String, Totals>>,
    now: &str,
) -> Markup {
    // An order can only be set for a provider that is configured.
    let movable = view.listed.state.config.providers.contains_key(provider);
    let rows = accounts.iter().enumerate().map(|(at, account)| {
        let (requests, tokens) = match used {
            None => ("-".to_string(), "-".to_string()),
            Some(used) => {
                let totals = used.get(&format!("{}/{}", account.provider, account.name));
                let requests = totals.map_or(0, |t| t.requests);
                let tokens = totals.map_or(0, |t| t.tokens);
                (count(requests as f64), count(tokens as f64))
            }
        };
        vec![
            text(&account.name),
            state(account, now),
            text(requests),
            text(tokens),
            actions(
                view,
                account,
                movable && at > 0,
                movable && at + 1 < accounts.len(),
            ),
        ]
    });
    let columns = [
        "Account",
        "State",
        "Requests today",
        "Tokens today",
        ACTIONS,
    ];
    let label = format!("Accounts of {provider}");
    table(&label, &columns, rows.collect())
}

/// What can be done with an account as it is now.
fn actions(view: &View, account: &AccountInfo, up: bool, down: bool) -> Markup {
    let at = format!("{}/accounts/{}", view.base, account.id);
    let name = account.name.as_str();
    // One that is ready has nothing to wake, one without a secret cannot be
    // enabled, and enabling an enabled one does not make its secret open.
    let stuck = account.state == "unreadable" && account.enabled;
    let enable =
        account.state != "active" && account.reason.as_deref() != Some(NO_SECRET) && !stuck;
    html! {
        @if up {
            (button(&view.token, &format!("{at}/up"), "Up", name))
        }
        @if down {
            (button(&view.token, &format!("{at}/down"), "Down", name))
        }
        @if enable {
            (button(&view.token, &format!("{at}/enable"), "Enable", name))
        }
        @if account.state != "disabled" {
            (link(&format!("{at}/disable"), "Disable", name))
        }
    }
}

/// The state in words, beside a dot that repeats it in colour.
fn state(account: &AccountInfo, now: &str) -> Markup {
    let reason = account.reason.as_deref().unwrap_or_default();
    let (kind, words) = match account.state.as_str() {
        "active" => ("ready", "Ready".to_string()),
        "cooling" => {
            let why = match reason {
                "quota" => "out of quota",
                "transient" => "after an error",
                "rejected" => "the request was rejected",
                other => other,
            };
            let until = account.until.as_deref().unwrap_or_default();
            (
                "resting",
                format!("Resting until {}, {why}", time(until, now)),
            )
        }
        "unreadable" => ("bad", format!("Secret unreadable: {reason}")),
        // Most reasons say so themselves.
        _ => match reason.strip_prefix("disabled ") {
            Some(how) => ("off", format!("Disabled {how}")),
            None if reason.is_empty() => ("off", "Disabled".to_string()),
            None => ("off", format!("Disabled: {reason}")),
        },
    };
    html! {
        span class={ "state " (kind) } { (words) }
        @if account.state == "unreadable" {
            span class="todo muted" {
                "Run "
                code {
                    @match account.kind {
                        AccountKind::ChatGpt => {
                            "torii account login " (account.provider) " " (account.name)
                        }
                        AccountKind::ApiKey => { "torii account replace " (account.id) }
                    }
                }
            }
        }
    }
}

/// `until` in UTC to the minute, with its date only when that is not today's.
/// Both are RFC 3339.
fn time(until: &str, now: &str) -> String {
    let (Some(date), Some(clock)) = (until.get(..10), until.get(11..16)) else {
        return until.to_string();
    };
    match now.get(..10) == Some(date) {
        true => format!("{clock} UTC"),
        false => format!("{date} {clock} UTC"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rest_names_its_day_only_when_that_is_not_today() {
        let now = "2027-01-15T08:00:00Z";

        assert_eq!(time("2027-01-15T14:20:09Z", now), "14:20 UTC");
        assert_eq!(time("2027-01-16T00:05:00Z", now), "2027-01-16 00:05 UTC");
        assert_eq!(time("soon", now), "soon");
    }
}
