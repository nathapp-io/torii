//! The fields that several forms share: which providers may be used, and the
//! grid of limits.

use axum::http::StatusCode;
use maud::{Html as Markup, html};

use super::{Refusal, wrong};
use crate::config::Config;
use crate::limits::{LimitRule, parse_rule};

/// The windows and metrics of the grid, each with its word in a limit, what
/// its row or column is headed, and how it is said after "Requests".
const WINDOWS: [(&str, &str, &str); 3] = [
    ("day", "Day", "per day"),
    ("week", "Week", "per week"),
    ("month", "Month", "per month"),
];
const METRICS: [(&str, &str); 3] = [
    ("requests", "Requests"),
    ("tokens", "Tokens"),
    ("cost", "Cost, USD"),
];

/// The field's value as sent, empty when it was not.
pub(super) fn value<'a>(sent: &'a [(String, String)], name: &str) -> &'a str {
    let found = sent.iter().find(|(found, _)| found == name);
    found.map_or("", |(_, value)| value.as_str())
}

/// Which providers a form shows as chosen.
#[derive(Default)]
pub(super) struct Choice {
    /// `None` while neither is chosen.
    all: Option<bool>,
    ticked: Vec<String>,
}

impl Choice {
    pub fn every() -> Choice {
        Choice {
            all: Some(true),
            ticked: Vec::new(),
        }
    }

    /// The stored list, as the listings give it. Nothing is chosen for one
    /// that cannot be read, so that nobody is given more by saving.
    pub fn stored(config: &Config, list: &Option<Vec<String>>) -> Choice {
        match list {
            _ if unreadable(config, list) => Choice::default(),
            None => Choice::every(),
            Some(list) => Choice {
                all: Some(false),
                ticked: list.clone(),
            },
        }
    }

    pub fn sent(sent: &[(String, String)]) -> Choice {
        let ticked = sent.iter().filter(|(name, _)| name == "provider");
        Choice {
            all: match value(sent, "providers") {
                "all" => Some(true),
                "only" => Some(false),
                _ => None,
            },
            ticked: ticked.map(|(_, id)| id.clone()).collect(),
        }
    }

    /// The list a function is given, where `None` is every provider. `before`
    /// is what was ticked when the form was opened.
    pub fn wanted(&self, before: &Choice) -> Result<Option<Vec<String>>, Refusal> {
        match self.all {
            None => Err(Refusal::invalid(
                "providers",
                "Choose which providers may be used.",
            )),
            // Ticks that would be dropped for every provider.
            Some(true) if self.contradicts(before) => Err(Refusal::invalid(
                "providers",
                "Ticks count only with \"Only the ticked providers\". Choose it, or untick them.",
            )),
            Some(true) => Ok(None),
            Some(false) => Ok(Some(self.ticked.clone())),
        }
    }

    /// Whether a box was ticked that every provider would drop. One that was
    /// ticked before is only left over.
    pub fn contradicts(&self, before: &Choice) -> bool {
        self.all == Some(true) && self.ticked.iter().any(|id| !before.ticked.contains(id))
    }

    /// Whether saving this would change the stored list. What is listed counts,
    /// not how often: a box is ticked once.
    pub fn differs(&self, stored: &Choice) -> bool {
        let sorted = |ticked: &[String]| {
            let mut ticked = ticked.to_vec();
            ticked.sort();
            ticked.dedup();
            ticked
        };
        let lists_differ = || sorted(&self.ticked) != sorted(&stored.ticked);
        stored.all != self.all || (self.all == Some(false) && lists_differ())
    }
}

/// What was chosen, and why it cannot be, apart: the first is only of use
/// when there is no reason in the second.
pub(super) fn apart(
    wanted: Result<Option<Vec<String>>, Refusal>,
) -> (Option<Vec<String>>, Result<(), Refusal>) {
    match wanted {
        Ok(providers) => (providers, Ok(())),
        Err(refusal) => (None, Err(refusal)),
    }
}

/// Whether the listings' stand-in for a list that cannot be read was given.
pub(super) fn unreadable(config: &Config, list: &Option<Vec<String>>) -> bool {
    let stand_in = |list: &Vec<String>| list.len() == 1 && list[0] == "unreadable";
    list.as_ref().is_some_and(stand_in) && !config.providers.contains_key("unreadable")
}

/// `stored` is the list as the listings give it, whose providers are offered
/// also when the config has them no more.
pub(super) fn providers(config: &Config, choice: &Choice, stored: &Option<Vec<String>>) -> Markup {
    let lost = unreadable(config, stored);
    let mut offered: Vec<&str> = config.providers.keys().map(String::as_str).collect();
    offered.sort_unstable();
    let listed = stored.iter().flatten().filter(|_| !lost);
    for id in listed.chain(&choice.ticked) {
        if !offered.contains(&id.as_str()) {
            offered.push(id);
        }
    }
    html! {
        fieldset id="providers" {
            legend { "Providers" }
            @if lost {
                p class="notice" { "The stored list cannot be read. Saving sets it anew." }
            }
            (radio("all", "Every provider, also ones added later", choice.all == Some(true)))
            (radio("only", "Only the ticked providers", choice.all == Some(false)))
            div class="ticks" {
                @for id in offered {
                    label class="option" {
                        input type="checkbox" name="provider" value=(id)
                            checked[choice.ticked.iter().any(|ticked| ticked == id)];
                        span {
                            (id)
                            @if !config.providers.contains_key(id) {
                                " " span class="muted" { "(not in the config)" }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn radio(value: &str, words: &str, chosen: bool) -> Markup {
    html! {
        label class="option" {
            input type="radio" name="providers" value=(value) checked[chosen] required;
            span { (words) }
        }
    }
}

/// The text of each cell of the grid, by window and then metric.
#[derive(Default)]
pub(super) struct Grid([[String; 3]; 3]);

impl Grid {
    /// The stored rules as the listings give them; `None` when they cannot be
    /// read.
    pub fn stored(texts: &[String]) -> Option<Grid> {
        let mut grid = Grid::default();
        for text in texts {
            let rule = parse_rule(text).ok()?;
            let written = rule.as_argument();
            let (name, ceiling) = written.split_once('=')?;
            let (window, metric) = name.split_once(':')?;
            let window = WINDOWS.iter().position(|(word, ..)| *word == window)?;
            let metric = METRICS.iter().position(|(word, _)| *word == metric)?;
            grid.0[window][metric] = ceiling.to_string();
        }
        Some(grid)
    }

    pub fn sent(sent: &[(String, String)]) -> Grid {
        Grid(WINDOWS.map(|(window, ..)| {
            METRICS.map(|(metric, _)| value(sent, &format!("{window}.{metric}")).to_string())
        }))
    }

    /// Each filled cell as `day:requests=500`, with the id of its field.
    fn cells(&self) -> impl Iterator<Item = (String, String)> {
        let cells = WINDOWS.iter().zip(&self.0).flat_map(|((window, ..), row)| {
            let cells = METRICS.iter().zip(row);
            cells.map(move |((metric, _), text)| (window, metric, text.trim()))
        });
        let filled = cells.filter(|(.., text)| !text.is_empty());
        filled.map(|(window, metric, text)| {
            let id = format!("{window}-{metric}");
            (id, format!("{window}:{metric}={}", number(text)))
        })
    }

    /// The rules as the functions take them.
    pub fn texts(&self) -> Vec<String> {
        self.cells().map(|(_, text)| text).collect()
    }

    /// Refused with every field whose number cannot be a limit, by its name.
    pub fn check(&self) -> Result<(), Refusal> {
        let failing = self.cells().filter(|(_, text)| parse_rule(text).is_err());
        let reasons: Vec<_> = failing
            .map(|(id, _)| {
                let message = format!("{} must be a number greater than 0.", heading(&id));
                (message, Some(id))
            })
            .collect();
        match reasons.is_empty() {
            true => Ok(()),
            false => Err(Refusal {
                status: StatusCode::BAD_REQUEST,
                reasons,
            }),
        }
    }

    /// Whether these are the stored rules. Stored ones that cannot be read are
    /// never the same.
    pub fn same_as(&self, stored: &[String]) -> bool {
        let read = |texts: &[String]| -> Option<Vec<LimitRule>> {
            texts.iter().map(|text| parse_rule(text).ok()).collect()
        };
        match (read(&self.texts()), read(stored)) {
            (Some(new), Some(old)) => {
                new.len() == old.len() && new.iter().all(|rule| old.contains(rule))
            }
            _ => false,
        }
    }
}

/// What the field with this id is called: `Requests per day`.
fn heading(id: &str) -> String {
    let all = WINDOWS.iter().flat_map(|(window, _, per)| {
        METRICS
            .iter()
            .map(move |(metric, column)| (format!("{window}-{metric}"), format!("{column} {per}")))
    });
    let mut named = all.filter(|(of, _)| of == id);
    named
        .next()
        .map_or_else(|| id.to_string(), |(_, name)| name)
}

/// Whether the stored limits cannot be read and the form says nothing of them.
/// A change of its other fields then leaves them as they are.
pub(super) fn untouched(grid: &Grid, stored: &[String], sent: &[(String, String)]) -> bool {
    Grid::stored(stored).is_none() && grid.texts().is_empty() && value(sent, "remove").is_empty()
}

/// Said when `untouched` limits were left.
pub(super) const LEFT: &str = "Its limits cannot be read and were left as they are.";

/// Saving an empty grid over limits that cannot be read would remove rules
/// that nobody has seen, so that takes a tick of its own.
pub(super) fn removal(
    grid: &Grid,
    stored: &[String],
    sent: &[(String, String)],
) -> Result<(), Refusal> {
    if Grid::stored(stored).is_some() {
        return Ok(());
    }
    let message = match (grid.texts().is_empty(), value(sent, "remove").is_empty()) {
        (true, true) => {
            "Every field is empty, so nothing was saved. \
             To remove the stored limits, tick \"Remove all limits\"."
        }
        (false, false) => {
            "\"Remove all limits\" counts only with every field empty. \
             Empty them, or untick it."
        }
        _ => return Ok(()),
    };
    Err(Refusal::invalid("limits", message))
}

/// `text` without its commas where they group thousands, as in 1,234,567.5.
/// Anything else stays as typed, so that 1,5 is refused and not read as 15.
fn number(text: &str) -> String {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let mut groups = whole.split(',');
    let first = groups.next().unwrap_or_default();
    let grouped = (1..=3).contains(&first.len())
        && !first.starts_with('0')
        && digits(first)
        && groups.all(|group| group.len() == 3 && digits(group))
        && digits(fraction);
    match grouped {
        true => text.replace(',', ""),
        false => text.to_string(),
    }
}

pub(super) fn limits(grid: &Grid, lost: bool, refusal: Option<&Refusal>) -> Markup {
    html! {
        fieldset id="limits" {
            legend { "Limits" }
            p class="muted" {
                "An empty field is no limit. A day, a week and a month count in UTC."
            }
            @if lost {
                p class="notice" { "The stored limits cannot be read. Saving sets them anew." }
            }
            div class="grid" {
                span {}
                @for (_, heading) in METRICS {
                    span class="column" aria-hidden="true" { (heading) }
                }
                @for ((window, heading, per), row) in WINDOWS.into_iter().zip(&grid.0) {
                    span class="row" aria-hidden="true" { (heading) }
                    @for ((metric, column), text) in METRICS.into_iter().zip(row) {
                        @let id = format!("{window}-{metric}");
                        @let wrong = wrong(refusal, &id);
                        input type="text" inputmode="decimal" autocomplete="off"
                            id=(id) name={ (window) "." (metric) } value=(text)
                            aria-label={ (column) " " (per) }
                            aria-invalid=[wrong.then_some("true")]
                            aria-describedby=[wrong.then_some("error")];
                    }
                }
            }
            @if lost {
                label class="option" {
                    input type="checkbox" name="remove" value="all";
                    span { "Remove all limits" }
                }
            }
        }
    }
}

/// A text field for a name, marked when the refusal is about it.
pub(super) fn name_field(id: &str, words: &str, text: &str, refusal: Option<&Refusal>) -> Markup {
    let wrong = wrong(refusal, id);
    html! {
        div class="field" {
            label for=(id) { (words) }
            input type="text" id=(id) name=(id) value=(text) autocomplete="off"
                autocapitalize="off" spellcheck="false" required
                aria-invalid=[wrong.then_some("true")]
                aria-describedby=[wrong.then_some("error")];
            p class="muted" { "1 to 64 characters of a-z 0-9 . _ -" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commas_are_taken_out_only_where_they_group_thousands() {
        let grouped = [
            ("1,000", "1000"),
            ("12,000", "12000"),
            ("1,234,567.5", "1234567.5"),
            ("1000", "1000"),
            ("1.5", "1.5"),
        ];
        for (typed, given) in grouped {
            assert_eq!(number(typed), given, "{typed}");
        }
        // As typed, for the function to refuse.
        for typed in [
            "1,5",
            "1,00",
            "1,0000",
            "1000,000",
            "0,500",
            ",500",
            "1,000,",
            "1,,000",
            "1.000,5",
            "1,000.0,0",
            ",",
            "ten,000",
        ] {
            assert_eq!(number(typed), typed);
        }
    }
}
