//! The requests that were refused today, by key and by project.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use maud::{Html as Markup, html};

use super::figures::count;
use super::layout::{Listed, View};
use crate::admin;
use crate::limits::{Window, window_start};
use crate::ui::numbers::WAIT;

/// How far back unknown keys are looked at: this hour and the one before.
const LATELY: Duration = Duration::from_secs(3600);
/// How many requests with an unknown key are more than a mistake.
const MANY: u64 = 20;

pub(super) struct Refusals(Option<Counts>);

struct Counts {
    today: HashMap<Option<i64>, u64>,
    unknown_lately: u64,
    lately_since: SystemTime,
}

impl Refusals {
    pub async fn read(listed: &Listed) -> Refusals {
        let now = listed.state.clock.now();
        let midnight = window_start(Window::Day, now);
        // The hour before may be yesterday's.
        let lately = now.checked_sub(LATELY).unwrap_or(now);
        let from = now.duration_since(midnight.min(lately)).unwrap_or(LATELY);
        let read = tokio::time::timeout(WAIT, admin::refused_since(&listed.state, from));
        let Ok(Ok(rows)) = read.await else {
            return Refusals(None);
        };
        let mut counts = Counts {
            today: HashMap::new(),
            unknown_lately: 0,
            lately_since: now,
        };
        for row in rows {
            if row.hour >= midnight {
                *counts.today.entry(row.key_id).or_default() += row.count;
            }
            if row.key_id.is_none() && row.hour + LATELY > lately {
                counts.unknown_lately += row.count;
                counts.lately_since = counts.lately_since.min(row.hour);
            }
        }
        Refusals(Some(counts))
    }

    /// Of all keys, known or not; `-` when it could not be read.
    pub fn today(&self) -> String {
        let counts = self.0.as_ref();
        counts.map_or("-".to_string(), |counts| {
            count(counts.today.values().sum::<u64>() as f64)
        })
    }

    pub fn of_key(&self, id: i64) -> Markup {
        said(self.key(id))
    }

    pub fn of_project(&self, view: &View, name: &str) -> Markup {
        let keys = view.listed.keys.iter().filter(|key| key.project == name);
        said(keys.map(|key| self.key(key.id)).sum())
    }

    fn key(&self, id: i64) -> u64 {
        let counts = self.0.as_ref();
        let of = counts.and_then(|counts| counts.today.get(&Some(id)));
        of.copied().unwrap_or_default()
    }

    /// How many requests with a key that is none came lately, and since when,
    /// if they are many.
    pub fn unknown(&self) -> Option<(u64, SystemTime)> {
        let counts = self.0.as_ref()?;
        (counts.unknown_lately >= MANY).then_some((counts.unknown_lately, counts.lately_since))
    }
}

/// Said under the requests of today, when there were any.
fn said(refused: u64) -> Markup {
    html! {
        @if refused > 0 {
            " " span class="beside refused" { (count(refused as f64)) " refused" }
        }
    }
}
