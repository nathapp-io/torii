//! What needs the operator, for the first page: what is refused now, and which
//! accounts cannot be used.

use std::collections::BTreeMap;

use maud::{Html as Markup, html};

use super::accounts::words;
use super::figures::{refused_until, rules, stamp, time};
use super::layout::View;
use super::refusals::Refusals;
use super::stopped;
use super::times::{self, LastUse};
use crate::admin::{AccountInfo, KeyInfo};
use crate::store::Scope;

struct Item {
    /// What it is about, and where that is, after the session's path.
    name: String,
    page: Option<String>,
    says: String,
    /// The time in `says`, for the script.
    at: Option<String>,
}

/// Nothing at all when all is well.
pub(super) fn attention(
    view: &View,
    accounts: &[AccountInfo],
    last: &LastUse,
    refused: &Refusals,
) -> Markup {
    let mut items = of_accounts(view, accounts);
    items.extend(of_limits(view));
    items.extend(of_times(view, last));
    items.extend(of_unknown_keys(view, refused));
    html! {
        @if view.numbers.missing() {
            p class="notice" { "Usage could not be read, so reached limits are not shown." }
        }
        @if !items.is_empty() {
            section class="attention" {
                h2 { "Needs attention" }
                ul {
                    @for item in &items {
                        li {
                            @if let Some(page) = &item.page {
                                a class="row-link" href={ (view.base) "/" (page) } { (item.name) }
                            } @else {
                                strong { (item.name) }
                            }
                            " "
                            span data-utc=[&item.at] { (item.says) }
                        }
                    }
                }
            }
        }
    }
}

/// First the providers with nothing left to answer with, then the accounts
/// that stopped by themselves. One that the operator disabled is as wanted.
fn of_accounts(view: &View, accounts: &[AccountInfo]) -> Vec<Item> {
    let now = stamp(view.listed.state.clock.now());
    let mut by: BTreeMap<&str, Vec<&AccountInfo>> = BTreeMap::new();
    for account in accounts {
        by.entry(&account.provider).or_default().push(account);
    }
    // Requests go only to a provider that is configured.
    let configured = &view.listed.state.config.providers;
    by.retain(|provider, _| configured.contains_key(*provider));
    let (some, none): (Vec<_>, Vec<_>) = by
        .into_iter()
        .partition(|(_, of)| of.iter().any(|account| account.state == "active"));
    let item = |name: String, says: String, at: Option<String>| Item {
        name,
        page: Some("accounts".to_string()),
        says,
        at,
    };
    // Resting ones are still tried when there is no other.
    let resting = |of: &[&AccountInfo]| of.iter().any(|account| account.state == "cooling");
    let failing = none.iter().filter(|(_, of)| !resting(of));
    let empty = failing.map(|(provider, _)| {
        let says = "No account can be used, so its requests fail.";
        item(format!("Provider {provider}"), says.to_string(), None)
    });
    let mut items: Vec<Item> = empty.collect();
    let mut stopped: Vec<&AccountInfo> = some
        .iter()
        .chain(&none)
        .flat_map(|(_, of)| of.iter().copied())
        .filter(|account| stopped_by_itself(account))
        .collect();
    stopped.sort_by_key(|account| (&account.provider, &account.name));
    items.extend(stopped.into_iter().map(|account| {
        let (_, says) = words(account, &now);
        let at = account.until.clone().filter(|_| account.state == "cooling");
        item(
            format!("Account {} of {}", account.name, account.provider),
            says,
            at,
        )
    }));
    items
}

fn stopped_by_itself(account: &AccountInfo) -> bool {
    let reason = account.reason.as_deref().unwrap_or("disabled");
    match account.state.as_str() {
        "active" => false,
        "disabled" => !reason.starts_with("disabled"),
        _ => true,
    }
}

/// The projects and then the keys whose own limits refuse requests, or cannot
/// be read, which refuses them too.
fn of_limits(view: &View) -> Vec<Item> {
    let clock = view.listed.state.clock.now();
    let item = |name: String, project: &str, readable: bool, until: Option<String>, scope| {
        let stopped = view.stopped_until(scope);
        let says = match (readable, &until) {
            (false, _) => "Its limits cannot be read, so its requests fail.".to_string(),
            (true, Some(until)) => {
                let ends = time(until, &stamp(clock));
                format!("Limit reached, refused until {ends}")
            }
            (true, None) => match stopped {
                Some(until) => stopped::words(until, &stamp(clock)),
                None => return None,
            },
        };
        Some(Item {
            name,
            page: Some(format!("projects/{project}")),
            says,
            at: until
                .or_else(|| stopped.map(str::to_string))
                .filter(|_| readable),
        })
    };
    let projects = view
        .listed
        .projects
        .iter()
        .filter(|project| project.enabled);
    let projects = projects.filter_map(|project| {
        let limits = rules(&project.limits);
        let scope = Scope::Project(project.id);
        let read = limits.as_deref().unwrap_or_default();
        let until = refused_until(read, scope, view.numbers, clock);
        let name = format!("Project {}", project.name);
        item(name, &project.name, limits.is_some(), until, scope)
    });
    // What an expired key would be refused for besides says nothing more.
    let keys = wanted(view).filter(|key| !times::expired(key, clock));
    let keys = keys.filter_map(|key| {
        let name = format!("Key {} in {}", key.label, key.project);
        let readable = rules(&key.limits).is_some();
        item(
            name,
            &key.project,
            readable,
            view.key_refused_until(key),
            Scope::Key(key.id),
        )
    });
    projects.chain(keys).collect()
}

/// The keys that expired, soon will, or that nobody uses.
fn of_times(view: &View, last: &LastUse) -> Vec<Item> {
    let now = view.listed.state.clock.now();
    let said = wanted(view).filter_map(|key| {
        let (says, at) = times::attention(key, last, now)?;
        Some(Item {
            name: format!("Key {} in {}", key.label, key.project),
            page: Some(format!("projects/{}", key.project)),
            says,
            at,
        })
    });
    said.collect()
}

/// Somebody who guesses keys, or a tool that was not given its new one.
fn of_unknown_keys(view: &View, refused: &Refusals) -> Option<Item> {
    let (count, since) = refused.unknown()?;
    let since = stamp(since);
    let from = time(&since, &stamp(view.listed.state.clock.now()));
    Some(Item {
        name: "Unknown keys".to_string(),
        page: None,
        says: format!("{count} requests with a key that torii does not know since {from}"),
        at: Some(since),
    })
}

/// The keys that the operator means to work: one of a disabled project is as
/// stopped as it was wanted.
fn wanted<'a>(view: &'a View) -> impl Iterator<Item = &'a KeyInfo> {
    view.listed.keys.iter().filter(|key| {
        let project = view.project_of(key);
        key.enabled && project.is_some_and(|project| project.enabled)
    })
}
