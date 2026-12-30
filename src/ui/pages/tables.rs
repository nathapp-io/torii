//! Tables and the links that choose what one shows.

use std::cmp::Reverse;
use std::time::Duration;

use maud::{Html as Markup, html};

use super::figures::{bar, cost, count, partial_note};
use crate::admin::UsageRow;
use crate::cost::Cost;

/// The columns that hold counts, which line up on the right.
const COUNTS: [&str; 8] = [
    "Keys",
    "Today",
    "Requests",
    "Requests today",
    "Tokens",
    "Tokens today",
    "Cost",
    "Unknown usage",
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
fn totalled(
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

pub(super) fn text(value: impl std::fmt::Display) -> Markup {
    html! { (value.to_string()) }
}

/// Requests, tokens and cost per group, the most used first.
pub(super) fn usage(label: &str, group: &str, rows: &[UsageRow], unknown: bool) -> Markup {
    if rows.is_empty() {
        return html! { p class="empty" { "No usage in this time." } };
    }
    let mut columns = vec![group, "Requests", "Tokens", "Cost"];
    if unknown {
        columns.push("Unknown usage");
    }
    let mut sorted: Vec<&UsageRow> = rows.iter().collect();
    // Stable, so that equal ones stay in the order of their names.
    sorted.sort_by_key(|row| Reverse(row.requests));
    let sum = sum(rows);
    let alone = rows.len() == 1;
    let cells = |name: &str, row: &UsageRow, share: bool| {
        let share = share.then(|| row.requests as f64 / sum.requests.max(1) as f64 * 100.0);
        let requests = html! {
            (count(row.requests as f64))
            @if let Some(percent) = share {
                span class="small-bar share" { (bar(percent, None)) }
            }
        };
        let mut cells = vec![
            text(name),
            requests,
            text(count(row.tokens as f64)),
            text(cost(&cost_of(row))),
        ];
        if unknown {
            cells.push(text(count(row.unknown_usage as f64)));
        }
        cells
    };
    let of_groups = sorted.iter().map(|row| match row.group.as_str() {
        // How the store writes requests that have none.
        "-" => cells(&format!("no {}", group.to_lowercase()), row, !alone),
        name => cells(name, row, !alone),
    });
    // The total of one row is that row.
    let total = (!alone).then(|| cells("Total", &sum, false));
    let partial = rows
        .iter()
        .chain([&sum])
        .any(|row| matches!(cost_of(row), Cost::Partial(_)));
    html! {
        (totalled(label, &columns, of_groups.collect(), total))
        @if partial { (partial_note()) }
    }
}

fn cost_of(row: &UsageRow) -> Cost {
    Cost::of(row.cost_usd, row.counted, row.unpriced)
}

fn sum(rows: &[UsageRow]) -> UsageRow {
    let of = |field: fn(&UsageRow) -> u64| rows.iter().map(field).fold(0, u64::saturating_add);
    UsageRow {
        group: String::new(),
        requests: of(|row| row.requests),
        tokens: of(|row| row.tokens),
        cost_usd: rows.iter().map(|row| row.cost_usd).sum(),
        unknown_usage: of(|row| row.unknown_usage),
        counted: of(|row| row.counted),
        unpriced: of(|row| row.unpriced),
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

/// The time ranges a page offers, the first of them when none is asked for.
pub(super) const RANGES: [(&str, &str, u64); 3] = [
    ("24h", "24 hours", 24),
    ("7d", "7 days", 7 * 24),
    ("30d", "30 days", 30 * 24),
];

/// The range asked for and how far back it goes.
pub(super) fn range(asked: Option<&str>) -> (&'static str, Duration) {
    let found = RANGES.iter().find(|(value, ..)| Some(*value) == asked);
    let (value, _, hours) = found.unwrap_or(&RANGES[0]);
    (value, Duration::from_secs(hours * 3600))
}
