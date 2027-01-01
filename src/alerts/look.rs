//! Which keys and projects need the operator now.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::Alert;
use super::watch::{Kind, Problem, Seen};
use crate::AppState;
use crate::admin::{self, ApiError, KeyInfo, ProjectInfo};
use crate::amounts::amount;
use crate::attention::{self, Expiry, LATELY};
use crate::calendar::{brief, rfc3339};
use crate::limits::{LimitRule, Metric, Window, parse_rule, window_end};
use crate::numbers::Numbers;
use crate::store::Scope;

/// For how long an expired key is news, as every start tells of it again.
const EXPIRED_FOR: Duration = attention::SOON;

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

    /// Whose limits are looked at, and the rules; `None` when they cannot be
    /// read.
    fn limited(&self, now: SystemTime) -> Vec<(Subject<'_>, Option<Vec<LimitRule>>)> {
        let rules = |texts: &[String]| -> Option<Vec<LimitRule>> {
            texts.iter().map(|text| parse_rule(text).ok()).collect()
        };
        let projects = self.projects.iter();
        let projects = projects.map(|one| (Subject::Project(one), rules(&one.limits)));
        let keys = self.keys.iter();
        let keys = keys.filter(|key| key.expires.is_none_or(|at| at > now));
        let keys = keys.map(|one| (Subject::Key(one), rules(&one.limits)));
        projects
            .chain(keys)
            .filter(|(_, rules)| rules.as_ref().is_none_or(|rules| !rules.is_empty()))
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
    for rule in limited
        .iter()
        .filter_map(|(_, rules)| rules.as_ref())
        .flatten()
    {
        if !windows.contains(&rule.window) {
            windows.push(rule.window);
        }
    }
    let numbers = Numbers::read(state, windows).await?;
    let stopped = admin::stopped(state, &listed.keys, &listed.projects).await?;
    for (subject, rules) in &limited {
        let Some(rules) = rules else {
            let name = subject.name();
            let text = format!("{name} fails every request, as its limits cannot be read.");
            let id = format!("unreadable:{:?}", subject.scope());
            let alert = subject.alert("limits_unreadable", text);
            problems.push(at_once(id, None, alert));
            continue;
        };
        for rule in rules {
            problems.extend(limit(*subject, rule, &numbers, percent, now));
        }
        if let Some(admin::Stopped { until, .. }) = stopped.get(&subject.scope()) {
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
        form: "",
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
