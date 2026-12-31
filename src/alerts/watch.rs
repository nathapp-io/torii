//! When a problem is worth telling: once it has lasted, once only, and that it
//! is over.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use super::Alert;

/// What is looked at together. What of it could not be read is not looked at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Accounts,
    Limits,
    Keys,
    Unknown,
}

pub(super) struct Problem {
    /// The same for as long as it is the same problem.
    pub id: String,
    /// How long it has to last.
    pub after: Duration,
    /// Not to be told now, as something else says it.
    pub quiet: bool,
    /// Not told again before then, also when it is over in between.
    pub until: Option<SystemTime>,
    pub alert: Alert,
}

/// All there is of one kind.
pub(super) struct Seen {
    pub kind: Kind,
    pub problems: Vec<Problem>,
    /// The ids of what looks well, but has not shown it yet.
    pub unproven: HashSet<String>,
    /// By id, what to say of what is well when it was told to be bad. What is
    /// in none of the three is gone, and nothing is said of it.
    pub well: HashMap<String, Alert>,
}

impl Seen {
    pub fn of(kind: Kind, problems: Vec<Problem>) -> Seen {
        Seen {
            kind,
            problems,
            unproven: HashSet::new(),
            well: HashMap::new(),
        }
    }
}

struct Known {
    kind: Kind,
    since: SystemTime,
    until: Option<SystemTime>,
    told: bool,
}

/// The problems there are. It is kept in memory, so a new start tells of those
/// that are left once more.
#[derive(Default)]
pub(super) struct Watch {
    known: HashMap<String, Known>,
}

impl Watch {
    /// What is to be told at `now`.
    pub fn step(&mut self, now: SystemTime, mut seen: Seen) -> Vec<Alert> {
        let mut alerts = Vec::new();
        let mut there = HashSet::new();
        for problem in seen.problems {
            let known = self.known.entry(problem.id.clone()).or_insert(Known {
                kind: seen.kind,
                since: now,
                until: None,
                told: false,
            });
            known.until = problem.until;
            let lasted = now.duration_since(known.since).unwrap_or_default();
            if !known.told && !problem.quiet && lasted >= problem.after {
                known.told = true;
                alerts.push(problem.alert);
            }
            there.insert(problem.id);
        }
        self.known.retain(|id, known| {
            if known.kind != seen.kind || there.contains(id) {
                return true;
            }
            let ends_later = known.until.is_some_and(|until| until > now);
            if known.told && (ends_later || seen.unproven.contains(id)) {
                return true;
            }
            if known.told {
                alerts.extend(seen.well.remove(id));
            }
            false
        });
        alerts
    }
}

#[cfg(test)]
mod tests;
