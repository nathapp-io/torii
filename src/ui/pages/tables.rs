//! Tables and the links that choose what one shows.

use std::cmp::Reverse;
use std::time::Duration;

use maud::{Html as Markup, html};

use super::chart::{Shown, cost_of, sum, trend};
use super::figures::{bar, cost, count, partial_note};
use crate::admin::{GroupHistory, History, UsageRow};
use crate::cost::Cost;
use crate::store::Step;

/// The columns that hold counts, which line up on the right.
const COUNTS: [&str; 13] = [
    "Keys",
    "Today",
    "Requests",
    "Requests today",
    "Tokens",
    "Tokens today",
    "Cost",
    "No usage reported",
    "Took",
    "Attempts",
    "Failed",
    "Usual start",
    "Slow start",
];

/// The column that holds a row's links and buttons.
pub(super) const ACTIONS: &str = "Actions";

/// The hidden field that says which project a form was made for.
pub(super) const PROJECT_ID: &str = "project_id";

/// A link to a form or a question about `name`.
pub(super) fn link(href: &str, words: &str, name: &str) -> Markup {
    html! {
        a class="quiet" href=(href) aria-label={ (words) " " (name) } { (words) }
    }
}

/// A button that changes something at once.
pub(super) fn button(token: &str, action: &str, words: &str, name: &str) -> Markup {
    styled_button("quiet", token, action, words, name, None)
}

pub(super) fn styled_button(
    class: &str,
    token: &str,
    action: &str,
    words: &str,
    name: &str,
    project: Option<i64>,
) -> Markup {
    html! {
        form method="post" action=(action) {
            input type="hidden" name="token" value=(token);
            @if let Some(id) = project {
                input type="hidden" name=(PROJECT_ID) value=(id);
            }
            button type="submit" class=(class) aria-label={ (words) " " (name) } { (words) }
        }
    }
}

/// A table whose first column heads its rows. Each cell repeats its column's
/// name, which shows on a narrow screen, where the rows are stacked.
pub(super) fn table(label: &str, columns: &[&str], rows: Vec<Vec<Markup>>) -> Markup {
    totalled(label, columns, rows, None)
}

/// `table` with a last row that sums up the others.
pub(super) fn totalled(
    label: &str,
    columns: &[&str],
    rows: Vec<Vec<Markup>>,
    total: Option<Vec<Markup>>,
) -> Markup {
    html! {
        table {
            caption { (label) }
            thead {
                tr {
                    @for column in columns {
                        th scope="col" class=[class(column)] { (column) }
                    }
                }
            }
            tbody {
                @for cells in rows { (row(columns, cells)) }
            }
            @if let Some(cells) = total {
                tfoot { (row(columns, cells)) }
            }
        }
    }
}

fn class(column: &str) -> Option<&'static str> {
    match column {
        ACTIONS => Some("actions"),
        column => COUNTS.contains(&column).then_some("count"),
    }
}

fn row(columns: &[&str], cells: Vec<Markup>) -> Markup {
    html! {
        tr {
            @for (at, cell) in cells.into_iter().enumerate() {
                @if at == 0 {
                    th scope="row" { (cell) }
                } @else {
                    td class=[columns.get(at).and_then(|column| class(column))]
                        data-label=[columns.get(at)] {
                        div { (cell) }
                    }
                }
            }
        }
    }
}

/// The name that heads a row, with the id that commands take.
pub(super) fn named(name: &str, id: i64) -> Markup {
    html! { span { (name) } " " span class="id" { "#" (id) } }
}

pub(super) fn text(value: impl std::fmt::Display) -> Markup {
    html! { (value.to_string()) }
}

/// How many rows have a trend. A caller may send any number of tags, and each
/// trend is many times the size of its row.
const TRENDS: usize = 50;

/// Requests, tokens and cost per group, the most used first, each with a trend
/// of what is `shown`.
pub(super) fn usage(
    label: &str,
    group: &str,
    history: &History,
    range: &Range,
    shown: Shown,
    unknown: bool,
) -> Markup {
    let groups = &history.groups;
    if groups.is_empty() {
        return html! { p class="empty" { "No usage in this time." } };
    }
    let over_time = format!("{} over time", shown.heading());
    let mut columns = vec![group, &over_time, "Requests", "Tokens", "Cost"];
    if unknown {
        columns.push("No usage reported");
    }
    let mut sorted: Vec<&GroupHistory> = groups.iter().collect();
    // Stable, so that equal ones stay in the order of their names.
    // The rest comes last, however much it is together.
    sorted.sort_by_key(|group| (group.total.group.is_empty(), Reverse(group.total.requests)));
    let others = sorted.iter().any(|group| group.total.group.is_empty());
    let sum = sum(groups.iter().map(|group| &group.total));
    let alone = groups.len() == 1;
    let cells = |name: &str, trend: Markup, row: &UsageRow, share: bool| {
        let share = share.then(|| row.requests as f64 / sum.requests.max(1) as f64 * 100.0);
        let requests = html! {
            (count(row.requests as f64))
            @if let Some(percent) = share {
                span class="small-bar share" { (bar(percent, None)) }
            }
        };
        let mut cells = vec![
            text(name),
            trend,
            requests,
            text(count(row.tokens as f64)),
            text(cost(&cost_of(row))),
        ];
        if unknown {
            cells.push(text(count(row.unknown_usage as f64)));
        }
        cells
    };
    let trend = |steps: &[UsageRow]| trend(steps, &history.starts, shown, range.step);
    let of_groups = sorted.iter().enumerate().map(|(at, one)| {
        let trend = if at < TRENDS {
            trend(&one.steps)
        } else {
            html! {}
        };
        let name = match one.total.group.as_str() {
            "" => "all others".to_string(),
            // How the store writes requests that have none.
            "-" => format!("no {}", group.to_lowercase()),
            name => name.to_string(),
        };
        cells(&name, trend, &one.total, !alone)
    });
    // The total of one row is that row.
    let total = (!alone).then(|| cells("Total", trend(&history.all()), &sum, false));
    let mut totals = groups.iter().map(|group| &group.total).chain([&sum]);
    let partial = totals.any(|row| matches!(cost_of(row), Cost::Partial(_)));
    html! {
        (totalled(label, &columns, of_groups.collect(), total))
        p class="muted" {
            @if !alone { "Each trend has its own scale: compare its shape, not its height. " }
            @if others { "Only the " (groups.len() - 1) " most used have a row of their own. " }
            @if groups.len() > TRENDS { "Only the " (TRENDS) " most used have a trend. " }
            "Days and hours count in UTC."
        }
        @if unknown {
            p class="muted" {
                "\u{201c}No usage reported\u{201d} counts requests that may cost money but did not "
                "say how many tokens they used. Token limits miss them, and so do cost limits "
                "unless the reply named its cost."
            }
        }
        @if partial { (partial_note()) }
    }
}

/// Links that choose one of a few values. Each is a value, its words, and
/// where it leads.
pub(super) fn choice(label: &str, chosen: &str, links: &[(&str, &str, String)]) -> Markup {
    html! {
        nav aria-label=(label) class="choice" {
            @for (value, words, href) in links {
                a href=(href) aria-current=[(*value == chosen).then_some("true")] { (words) }
            }
        }
    }
}

/// A time that a page can show: whole hours or days up to now, as limits count.
pub(super) struct Range {
    pub value: &'static str,
    pub words: &'static str,
    pub step: Step,
    pub steps: u32,
    /// Which bars of the chart have room for their name.
    pub named_every: usize,
}

impl Range {
    pub fn span(&self) -> Duration {
        self.step.length() * self.steps
    }
}

const fn of(
    value: &'static str,
    words: &'static str,
    step: Step,
    steps: u32,
    named_every: usize,
) -> Range {
    Range {
        value,
        words,
        step,
        steps,
        named_every,
    }
}

/// The ranges offered, the first of them when none is asked for.
pub(super) static RANGES: [Range; 3] = [
    of("24h", "24 hours", Step::Hour, 24, 4),
    of("7d", "7 days", Step::Day, 7, 1),
    of("30d", "30 days", Step::Day, 30, 5),
];

pub(super) fn range(asked: Option<&str>) -> &'static Range {
    let found = RANGES.iter().find(|range| Some(range.value) == asked);
    found.unwrap_or(&RANGES[0])
}
