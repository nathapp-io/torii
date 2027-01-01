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
    /// What about it is told: when that changes, it is told again.
    pub form: &'static str,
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

/// What has changed about what is to be told, each with the id of its problem.
pub(super) enum News {
    /// To be told, in place of what was to be told of it so far.
    Tell(String, Alert),
    /// No longer to be told.
    Drop(String),
}

struct Known {
    kind: Kind,
    since: SystemTime,
    until: Option<SystemTime>,
    /// The form that was last given out to be told.
    given: Option<&'static str>,
    /// The form that was told last: what the operator knows.
    told: Option<&'static str>,
    /// It is over, which was given out to be told.
    over: bool,
}

/// The problems there are, and those whose end was not told yet. It is kept in
/// memory, so a new start tells of those that are left once more.
#[derive(Default)]
pub(super) struct Watch {
    known: HashMap<String, Known>,
}

impl Watch {
    /// Notes that what was given out of the problem is not to be told. It is not
    /// given out again while the problem lasts.
    pub fn was_held_back(&mut self, id: &str) {
        if self.known.get(id).is_some_and(|known| known.over) {
            self.known.remove(id);
        }
    }

    /// Notes that what was given out of the problem was told.
    pub fn was_told(&mut self, id: &str) {
        match self.known.get_mut(id) {
            Some(known) if known.over => {
                self.known.remove(id);
            }
            Some(known) => known.told = known.given,
            None => {}
        }
    }

    /// What is to be told at `now`.
    pub fn step(&mut self, now: SystemTime, mut seen: Seen) -> Vec<News> {
        let mut news = Vec::new();
        let mut there = HashSet::new();
        for problem in seen.problems {
            let known = self.known.entry(problem.id.clone()).or_insert(Known {
                kind: seen.kind,
                since: now,
                until: None,
                given: None,
                told: None,
                over: false,
            });
            if known.over {
                // Back before its end was told, so that is no longer to be.
                (known.over, known.since) = (false, now);
                known.given = known.told;
                news.push(News::Drop(problem.id.clone()));
            }
            known.until = problem.until;
            // A clock that was set back must not put it off.
            known.since = known.since.min(now);
            let lasted = now.duration_since(known.since).unwrap_or_default();
            if known.given != known.told && known.told == Some(problem.form) {
                // As it was told, and no longer as it was to be told since.
                known.given = known.told;
                news.push(News::Drop(problem.id.clone()));
            }
            if known.given != Some(problem.form) && !problem.quiet && lasted >= problem.after {
                known.given = Some(problem.form);
                news.push(News::Tell(problem.id.clone(), problem.alert));
            }
            there.insert(problem.id);
        }
        self.known.retain(|id, known| {
            if known.kind != seen.kind || there.contains(id) {
                return true;
            }
            if known.given.is_some() && seen.unproven.contains(id) {
                return true;
            }
            let well = seen.well.remove(id);
            if known.over && well.is_some() {
                return true;
            }
            // What was given out and not told is so no longer.
            let waits = known.given != known.told || known.over;
            known.given = known.told;
            let ends_later = known.until.is_some_and(|until| until > now);
            let well = well.filter(|_| known.told.is_some() && !ends_later);
            known.over = well.is_some();
            match well {
                Some(alert) => news.push(News::Tell(id.clone(), alert)),
                None if waits => news.push(News::Drop(id.clone())),
                None => {}
            }
            known.over || (known.told.is_some() && ends_later)
        });
        news
    }
}

#[cfg(test)]
mod tests;
