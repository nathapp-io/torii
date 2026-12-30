//! Usage over time: a chart of all of it, and a trend for each row of a table.
//! The figures are drawn here, so the chart is whole without the script.

use std::time::SystemTime;

use maud::{Html as Markup, html};

use super::figures::{cost, count, stamp};
use super::tables::{Range, choice, table, text};
use crate::admin::{History, UsageRow};
use crate::cost::Cost;
use crate::store::Step;

/// The lines above the base of the chart.
const LINES: u32 = 4;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Which of the figures is drawn.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Shown {
    Requests,
    Tokens,
    Cost,
}

/// What a page offers, the first of them when none is asked for.
pub(super) const SHOWN: [(&str, &str, Shown); 3] = [
    ("requests", "Requests", Shown::Requests),
    ("tokens", "Tokens", Shown::Tokens),
    ("cost", "Cost", Shown::Cost),
];

impl Shown {
    pub fn asked(asked: Option<&str>) -> (&'static str, Shown) {
        let found = SHOWN.iter().find(|(value, ..)| Some(*value) == asked);
        let (value, _, shown) = found.unwrap_or(&SHOWN[0]);
        (value, *shown)
    }

    pub fn heading(self) -> &'static str {
        match self {
            Shown::Requests => "Requests",
            Shown::Tokens => "Tokens",
            Shown::Cost => "Cost",
        }
    }

    fn amount(self, row: &UsageRow) -> f64 {
        match self {
            Shown::Requests => row.requests as f64,
            Shown::Tokens => row.tokens as f64,
            Shown::Cost => row.cost_usd,
        }
    }

    fn words(self, row: &UsageRow) -> String {
        match self {
            Shown::Cost => cost(&cost_of(row)),
            _ => count(self.amount(row)),
        }
    }
}

pub(super) fn cost_of(row: &UsageRow) -> Cost {
    Cost::of(row.cost_usd, row.counted, row.unpriced)
}

pub(super) fn sum<'a>(rows: impl Iterator<Item = &'a UsageRow>) -> UsageRow {
    rows.fold(UsageRow::default(), |mut sum, row| {
        sum.add(row);
        sum
    })
}

/// `12 Jan`, or `09:00` for an hour. In UTC.
fn name(start: SystemTime, step: Step) -> String {
    let start = stamp(start);
    match step {
        Step::Hour => start.get(11..16).unwrap_or_default().to_string(),
        Step::Day => {
            let number = |at| start.get(at).and_then(|n: &str| n.parse::<usize>().ok());
            let month = number(5..7).and_then(|month| MONTHS.get(month.wrapping_sub(1)));
            let day = number(8..10).unwrap_or_default();
            format!("{day} {}", month.unwrap_or(&""))
        }
    }
}

/// Where the most was used, the first time of several.
fn most(steps: &[UsageRow], shown: Shown) -> Option<usize> {
    let amounts = steps.iter().map(|row| shown.amount(row)).enumerate();
    let most = amounts.reduce(|most, next| if next.1 > most.1 { next } else { most });
    most.filter(|(_, amount)| *amount > 0.0).map(|(at, _)| at)
}

/// `Most: 6 on 12 Jan`
fn most_words(steps: &[UsageRow], names: &[String], shown: Shown, step: Step) -> Option<String> {
    let at = most(steps, shown)?;
    let on = match step {
        Step::Hour => "at",
        Step::Day => "on",
    };
    Some(format!(
        "Most: {} {on} {}",
        shown.words(&steps[at]),
        names[at]
    ))
}

/// The chart, and where its other figures are: `links` as `choice` takes them.
pub(super) fn chart(
    history: &History,
    range: &Range,
    shown: Shown,
    links: &[(&str, &str, String)],
) -> Markup {
    let names: Vec<String> = history
        .starts
        .iter()
        .map(|at| name(*at, range.step))
        .collect();
    let steps = history.all();
    let total = sum(steps.iter());
    let unit = match shown {
        Shown::Requests => "requests",
        Shown::Tokens => "tokens",
        // Without a sum the figure says so itself.
        Shown::Cost => match cost_of(&total) {
            Cost::None | Cost::Unpriced => "",
            _ => "spent",
        },
    };
    let chosen = SHOWN.iter().find(|(.., of)| *of == shown);
    html! {
        section class="chart" {
            h2 class="hidden" { "Over time" }
            div class="heading" {
                p { strong { (shown.words(&total)) } " " span class="muted" { (unit) " in " (range.words) } }
                (choice("Shown in the chart", chosen.map_or("", |(value, ..)| value), links))
            }
            @if let Some(most) = most_words(&steps, &names, shown, range.step) {
                (plot(&steps, &names, shown, range, &most))
                (figures(&steps, &names, shown, range))
            } @else {
                p class="empty" {
                    @match (shown, cost_of(&total)) {
                        (Shown::Cost, Cost::Unpriced) => {
                            "No price is set for this usage, so there is no cost to draw."
                        }
                        _ => "There is nothing to draw in this time."
                    }
                }
            }
        }
    }
}

fn plot(steps: &[UsageRow], names: &[String], shown: Shown, range: &Range, said: &str) -> Markup {
    let peak = most(steps, shown);
    let highest = peak.map_or(0.0, |at| shown.amount(&steps[at]));
    let line = line(highest, shown);
    let top = line * f64::from(LINES);
    let last = steps.len().saturating_sub(1);
    let per = match range.step {
        Step::Hour => "hour",
        Step::Day => "day",
    };
    let (first_name, last_name) = (names.first(), names.last());
    let label = format!(
        "{} per {per} from {} to {}. {said}. The table below has every figure.",
        shown.heading(),
        first_name.map_or("", String::as_str),
        last_name.map_or("", String::as_str),
    );
    html! {
        div class="plot" role="img" tabindex="0" aria-label=(label) {
            div class="scale" {
                @for nth in (0..=LINES).rev() {
                    span { (tick(line * f64::from(nth), top, shown)) }
                }
            }
            div class={ "bars of-" (steps.len()) } {
                @for (at, row) in steps.iter().enumerate() {
                    // Never so low that it reads as nothing.
                    @let percent = match shown.amount(row) {
                        amount if amount > 0.0 => (amount / top * 100.0).max(1.0),
                        _ => 0.0,
                    };
                    div class={
                        "column"
                        @if at > last / 2 { " late" }
                    } {
                        svg width="100%" height="100%" {
                            @if percent > 0.0 { (column(percent)) }
                            @if peak == Some(at) {
                                text x="50%" y=(format!("{:.1}%", 100.0 - percent)) dy="-6" {
                                    (shown.words(row))
                                }
                            }
                        }
                        @if (last - at).is_multiple_of(range.named_every) {
                            // Every other one goes where there is no room.
                            @let less = (last - at) / range.named_every % 2 == 1;
                            span class={ "name" @if less { " less" } } { (names[at]) }
                        }
                        span class="tip" {
                            strong { (shown.words(row)) }
                            " " (names[at]) @if at == last { ", so far" }
                        }
                    }
                }
            }
        }
    }
}

/// A bar with round corners at its top only: it goes on below the base, where
/// the inner drawing ends.
fn column(percent: f64) -> Markup {
    html! {
        svg width="100%" height="100%" {
            rect x="50%" y=(format!("{:.1}%", 100.0 - percent)) width="70%" height="110%" rx="4" {}
        }
    }
}

/// The chart in words, for who cannot see or point at it.
fn figures(steps: &[UsageRow], names: &[String], shown: Shown, range: &Range) -> Markup {
    let last = steps.len().saturating_sub(1);
    let rows = steps
        .iter()
        .zip(names)
        .enumerate()
        .map(|(at, (row, name))| {
            let so_far = if at == last { ", so far" } else { "" };
            vec![text(format!("{name}{so_far}")), text(shown.words(row))]
        });
    let first = match range.step {
        Step::Hour => "Hour, UTC",
        Step::Day => "Day, UTC",
    };
    html! {
        details {
            summary { "Show the chart as a table" }
            (table("Usage over time", &[first, shown.heading()], rows.collect()))
        }
    }
}

/// The steps of one row, small and to a scale of their own.
pub(super) fn trend(steps: &[UsageRow], starts: &[SystemTime], shown: Shown, step: Step) -> Markup {
    let names: Vec<String> = starts.iter().map(|at| name(*at, step)).collect();
    let highest = most(steps, shown).map_or(0.0, |at| shown.amount(&steps[at]));
    let slot = 100.0 / steps.len().max(1) as f64;
    html! {
        @if let Some(said) = most_words(steps, &names, shown, step) {
            svg class="trend" width="150" height="28" role="img" aria-label=(said) {
                @for (at, row) in steps.iter().enumerate() {
                    @let amount = shown.amount(row);
                    @if amount > 0.0 {
                        // Never so low that it reads as nothing.
                        @let height = (amount / highest * 100.0).max(6.0);
                        rect x=(format!("{:.2}%", at as f64 * slot))
                            y=(format!("{:.1}%", 100.0 - height))
                            width=(format!("{:.2}%", slot * 0.75))
                            height=(format!("{height:.1}%")) {}
                    }
                }
            }
        } @else {
            "-"
        }
    }
}

/// The distance between two lines: 1, 2, 2.5 or 5 times a power of ten, and a
/// whole number of requests or tokens.
fn line(highest: f64, shown: Shown) -> f64 {
    let least = highest / f64::from(LINES);
    let power = 10f64.powf(least.log10().floor());
    let round = [1.0, 2.0, 2.5, 5.0, 10.0].map(|times| times * power);
    let line = round.into_iter().find(|line| *line >= least);
    let line = line.unwrap_or(10.0 * power);
    match shown {
        Shown::Cost => line,
        _ => line.max(1.0).ceil(),
    }
}

/// A figure of the scale, short when the highest is long.
fn tick(value: f64, top: f64, shown: Shown) -> String {
    let (over, unit) = match top {
        t if t >= 1e9 => (1e9, "B"),
        t if t >= 1e6 => (1e6, "M"),
        t if t >= 1e4 => (1e3, "K"),
        _ => (1.0, ""),
    };
    let sign = if shown == Shown::Cost { "$" } else { "" };
    if value == 0.0 {
        return format!("{sign}0");
    }
    if over == 1.0 && shown != Shown::Cost {
        return count(value);
    }
    // As many places as a line of the scale can need, and none of them 0.
    let places = (2.0 - (top / over).log10().floor()).clamp(0.0, 9.0) as usize;
    let written = format!("{:.places$}", value / over);
    let written = match written.contains('.') {
        true => written.trim_end_matches('0').trim_end_matches('.'),
        false => written.as_str(),
    };
    format!("{sign}{written}{unit}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale(highest: f64, shown: Shown) -> Vec<String> {
        let line = line(highest, shown);
        let top = line * f64::from(LINES);
        let ticks = (0..=LINES).map(|nth| tick(line * f64::from(nth), top, shown));
        ticks.collect()
    }

    #[test]
    fn a_scale_has_round_figures_and_holds_the_highest() {
        let cases = [
            (1.0, Shown::Requests, ["0", "1", "2", "3", "4"]),
            (9.0, Shown::Requests, ["0", "3", "6", "9", "12"]),
            (
                1716.0,
                Shown::Requests,
                ["0", "500", "1,000", "1,500", "2,000"],
            ),
            (30_000.0, Shown::Tokens, ["0", "10K", "20K", "30K", "40K"]),
            (
                9_500_000.0,
                Shown::Tokens,
                ["0", "2.5M", "5M", "7.5M", "10M"],
            ),
            (2.95, Shown::Cost, ["$0", "$1", "$2", "$3", "$4"]),
            (
                0.07,
                Shown::Cost,
                ["$0", "$0.02", "$0.04", "$0.06", "$0.08"],
            ),
            (
                0.0042,
                Shown::Cost,
                ["$0", "$0.002", "$0.004", "$0.006", "$0.008"],
            ),
        ];
        for (highest, shown, ticks) in cases {
            assert_eq!(scale(highest, shown), ticks, "{highest}");
            assert!(line(highest, shown) * f64::from(LINES) >= highest);
        }
    }
}
