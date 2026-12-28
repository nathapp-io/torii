//! Tables and the links that choose what one shows.

use std::time::Duration;

use maud::{Html as Markup, html};

use super::figures::count;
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
    "Cost, USD",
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
    let count = |column: &&str| match *column {
        ACTIONS => Some("actions"),
        column => COUNTS.contains(&column).then_some("count"),
    };
    html! {
        table {
            caption { (label) }
            thead {
                tr {
                    @for column in columns {
                        th scope="col" class=[count(column)] { (column) }
                    }
                }
            }
            tbody {
                @for row in rows {
                    tr {
                        @for (at, cell) in row.into_iter().enumerate() {
                            @if at == 0 {
                                th scope="row" { (cell) }
                            } @else {
                                td class=[columns.get(at).and_then(count)] data-label=[columns.get(at)] {
                                    div { (cell) }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn text(value: impl std::fmt::Display) -> Markup {
    html! { (value.to_string()) }
}

/// Requests, tokens and cost per group.
pub(super) fn usage(label: &str, group: &str, rows: &[UsageRow], unknown: bool) -> Markup {
    if rows.is_empty() {
        return html! { p class="empty" { "No usage in this time." } };
    }
    let mut columns = vec![group, "Requests", "Tokens", "Cost, USD"];
    if unknown {
        columns.push("Unknown usage");
    }
    let rows = rows.iter().map(|row| {
        let cost = Cost::of(row.cost_usd, row.counted, row.unpriced);
        let mut cells = vec![
            text(&row.group),
            text(count(row.requests as f64)),
            text(count(row.tokens as f64)),
            text(cost.to_string()),
        ];
        if unknown {
            cells.push(text(count(row.unknown_usage as f64)));
        }
        cells
    });
    table(label, &columns, rows.collect())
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
