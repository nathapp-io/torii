//! What needs the operator now.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::Alert;
use super::watch::{Kind, Problem, Seen};
use crate::AppState;
use crate::admin::{self, AccountInfo, ApiError, KeyInfo, ProjectInfo};
use crate::amounts::amount;
use crate::attention::{self, Expiry, LATELY, OfProvider};
use crate::calendar::{brief, rfc3339};
use crate::limits::{LimitRule, Metric, Window, parse_rule, window_end};
use crate::numbers::Numbers;
use crate::store::Scope;

/// How long a provider has no ready account before that is told.
const PROVIDER_AFTER: Duration = Duration::from_secs(2 * 60);
/// The same for an account beside a ready one.
const ACCOUNT_AFTER: Duration = Duration::from_secs(10 * 60);
/// For how long an expired key is news, as every start tells of it again.
const EXPIRED_FOR: Duration = attention::SOON;

pub(super) async fn accounts(state: &AppState) -> Result<Seen, ApiError> {
    let accounts = admin::accounts(state).await?;
    let now = rfc3339(state.clock.now());
    let mut seen = Seen::of(Kind::Accounts, Vec::new());
    for of in attention::by_provider(&accounts, &state.config.providers) {
        let told_for_all = provider(state, &of, &now, &mut seen);
        for one in &of.accounts {
            account(state, one, &now, told_for_all, &mut seen);
        }
    }
    Ok(seen)
}

/// Whether the account has answered since it last rested. One whose rest ran
/// out may fail again at its next request.
fn is_proven(state: &AppState, account: &AccountInfo) -> bool {
    account.state == "active" && state.pool.is_proven(account.id)
}

/// Returns whether the provider is out of use, so that its accounts are not
/// told of one by one.
fn provider(state: &AppState, of: &OfProvider, now: &str, seen: &mut Seen) -> bool {
    let name = of.provider;
    let id = format!("provider:{name}");
    if of.accounts.iter().any(|one| is_proven(state, one)) {
        let text = format!("Provider {name} works again.");
        let alert = Alert::new("provider_ready", text).of_provider(name);
        seen.well.insert(id, alert);
        return false;
    }
    if of.has_ready() {
        seen.unproven.insert(id);
        return false;
    }
    let stopped = of.accounts.iter();
    let stopped: Vec<_> = stopped
        .filter(|one| attention::stopped_by_itself(one))
        .collect();
    // The operator disabled them all, and knows.
    if stopped.is_empty() {
        return false;
    }
    let each = stopped.iter().map(|one| {
        let words = attention::words(one, now);
        format!(" Account {}: {words}.", one.name)
    });
    let text = format!(
        "Provider {name} has no ready account, so its requests may fail.{}",
        each.collect::<String>()
    );
    // A single one that is disabled is told of at once, which says it all.
    let said = stopped.len() == 1 && stopped[0].state == "disabled";
    seen.problems.push(Problem {
        id,
        after: PROVIDER_AFTER,
        quiet: said,
        until: None,
        alert: Alert::new("provider_not_ready", text).of_provider(name),
    });
    true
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
    if attention::stopped_by_itself(one) {
        let disabled = one.state == "disabled";
        let words = attention::words(one, now);
        seen.problems.push(Problem {
            id,
            after: if disabled {
                Duration::ZERO
            } else {
                ACCOUNT_AFTER
            },
            quiet: told_for_all && !disabled,
            until: None,
            alert: alert(
                "account_not_ready",
                format!("{name} is out of use. {words}."),
            ),
        });
    } else if is_proven(state, one) {
        let text = format!("{name} works again.");
        seen.well.insert(id, alert("account_ready", text));
    } else if one.state == "active" {
        seen.unproven.insert(id);
    }
}

/// The keys and projects that are meant to work.
pub(super) struct Listed {
    pub keys: Vec<KeyInfo>,
    pub projects: Vec<ProjectInfo>,
}

impl Listed {
    pub async fn read(state: &AppState) -> Result<Listed, ApiError> {
        let projects = admin::projects(state).await?;
        let keys = admin::keys(state).await?;
        let now = state.clock.now();
        Ok(Listed {
            keys: attention::wanted(&keys, &projects)
                .filter(|key| match attention::expiry(key, now) {
                    Some(Expiry::Ended(at)) => at + EXPIRED_FOR > now,
                    _ => true,
                })
                .cloned()
                .collect(),
            projects: projects.into_iter().filter(|one| one.enabled).collect(),
        })
    }

    /// Whose limits are looked at: name, scope and rules.
    fn limited(&self, now: SystemTime) -> Vec<(Subject<'_>, Vec<LimitRule>)> {
        let rules = |texts: &[String]| -> Vec<LimitRule> {
            let read = texts.iter().filter_map(|text| parse_rule(text).ok());
            read.collect()
        };
        let projects = self.projects.iter();
        let projects = projects.map(|one| (Subject::Project(one), rules(&one.limits)));
        let keys = self.keys.iter();
        let keys = keys.filter(|key| key.expires.is_none_or(|at| at > now));
        let keys = keys.map(|one| (Subject::Key(one), rules(&one.limits)));
        projects
            .chain(keys)
            .filter(|(_, rules)| !rules.is_empty())
            .collect()
    }
}

#[derive(Clone, Copy)]
enum Subject<'a> {
    Key(&'a KeyInfo),
    Project(&'a ProjectInfo),
}

impl Subject<'_> {
    fn scope(self) -> Scope {
        match self {
            Subject::Key(key) => Scope::Key(key.id),
            Subject::Project(project) => Scope::Project(project.id),
        }
    }

    fn name(self) -> String {
        match self {
            Subject::Key(key) => format!("Key {} in {}", key.label, key.project),
            Subject::Project(project) => format!("Project {}", project.name),
        }
    }

    fn alert(self, event: &'static str, text: String) -> Alert {
        let (key, project) = match self {
            Subject::Key(key) => (Some(key.label.clone()), key.project.clone()),
            Subject::Project(project) => (None, project.name.clone()),
        };
        Alert {
            key,
            project: Some(project),
            ..Alert::new(event, text)
        }
    }
}

/// Reads the ledger, which takes longer the more was used.
pub(super) async fn limits(
    state: &AppState,
    listed: &Listed,
    percent: u8,
) -> Result<Seen, ApiError> {
    let now = state.clock.now();
    let limited = listed.limited(now);
    let mut problems = Vec::new();
    if limited.is_empty() {
        return Ok(Seen::of(Kind::Limits, problems));
    }
    let mut windows: Vec<Window> = Vec::new();
    for rule in limited.iter().flat_map(|(_, rules)| rules) {
        if !windows.contains(&rule.window) {
            windows.push(rule.window);
        }
    }
    let numbers = Numbers::read(state, windows).await?;
    let stopped = admin::stopped(state, &listed.keys, &listed.projects).await?;
    for (subject, rules) in &limited {
        for rule in rules {
            problems.extend(limit(*subject, rule, &numbers, percent, now));
        }
        if let Some(until) = stopped.get(&subject.scope()) {
            let text = format!(
                "{} is stopped, as a request could not be counted. {}",
                subject.name(),
                refused(until, now)
            );
            problems.push(at_once(
                format!("stopped:{:?}:{until}", subject.scope()),
                None,
                subject.alert("stopped", text),
            ));
        }
    }
    Ok(Seen::of(Kind::Limits, problems))
}

fn limit(
    subject: Subject,
    rule: &LimitRule,
    numbers: &Numbers,
    percent: u8,
    now: SystemTime,
) -> Option<Problem> {
    let used = numbers.used(subject.scope(), rule.window, rule.metric)?;
    let full = used / rule.ceiling * 100.0;
    let ends = window_end(rule.window, now);
    let unit = match rule.metric {
        Metric::Requests => " requests",
        Metric::Tokens => " tokens",
        Metric::CostUsd => "",
    };
    let window = match rule.window {
        Window::Day => "a day",
        Window::Week => "a week",
        Window::Month => "a month",
    };
    let of = format!(
        "its limit of {}{unit} {window}.",
        amount(rule.metric, rule.ceiling)
    );
    let name = subject.name();
    let (event, text) = if rule.is_reached_by(used) {
        let refused = refused(&rfc3339(ends), now);
        (
            "limit_reached",
            format!("{name} has reached {of} {refused}"),
        )
    } else if full >= f64::from(percent) {
        // Rounded down, so that only a reached one reads as full.
        (
            "limit_near",
            format!("{name} has used {}% of {of}", full.floor()),
        )
    } else {
        return None;
    };
    let limit = rule.as_argument();
    let end = ends
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let id = format!("{event}:{:?}:{limit}:{end}", subject.scope());
    let alert = Alert {
        limit: Some(limit),
        ..subject.alert(event, text)
    };
    Some(at_once(id, Some(ends), alert))
}

fn refused(until: &str, now: SystemTime) -> String {
    let until = brief(until, &rfc3339(now));
    format!("Its requests are refused until {until}.")
}

fn at_once(id: String, until: Option<SystemTime>, alert: Alert) -> Problem {
    Problem {
        id,
        after: Duration::ZERO,
        quiet: false,
        until,
        alert,
    }
}

pub(super) fn expiries(listed: &Listed, now: SystemTime) -> Seen {
    let problems = listed.keys.iter().filter_map(|key| {
        let name = Subject::Key(key).name();
        let short = |at| brief(&rfc3339(at), &rfc3339(now));
        let (event, at, text) = match attention::expiry(key, now)? {
            Expiry::Soon(at) => ("key_expires", at, format!("{name} expires {}.", short(at))),
            Expiry::Ended(at) => {
                let text = format!("{name} expired {}. Its requests are refused.", short(at));
                ("key_expired", at, text)
            }
        };
        let id = format!("{event}:{}:{}", key.id, rfc3339(at));
        Some(at_once(id, None, Subject::Key(key).alert(event, text)))
    });
    Seen::of(Kind::Keys, problems.collect())
}

pub(super) async fn unknown_keys(state: &AppState) -> Result<Seen, ApiError> {
    let now = state.clock.now();
    let rows = admin::refused_since(state, LATELY).await?;
    let problems = attention::unknown_keys(&rows, now).map(|(count, since)| {
        let since = brief(&rfc3339(since), &rfc3339(now));
        let text =
            format!("{count} requests came with a key that torii does not know since {since}.");
        at_once(
            "unknown_keys".into(),
            None,
            Alert::new("unknown_keys", text),
        )
    });
    Ok(Seen::of(Kind::Unknown, problems.into_iter().collect()))
}
