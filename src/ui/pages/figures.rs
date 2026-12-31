//! How counts, limits and their bars are written.

use std::time::SystemTime;

use maud::{Html as Markup, html};

use crate::calendar;
use crate::cost::Cost;
use crate::limits::{LimitRule, Metric, Window, parse_rule, window_end};
use crate::store::Scope;
use crate::ui::numbers::{Numbers, Total};

/// The rules as the listings give them; `None` when they cannot be read.
pub(super) fn rules(texts: &[String]) -> Option<Vec<LimitRule>> {
    texts.iter().map(|text| parse_rule(text).ok()).collect()
}

/// A whole number with a comma at every thousand.
pub(super) fn count(value: f64) -> String {
    let digits = format!("{value:.0}");
    let mut written = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            written.push(',');
        }
        written.push(digit);
    }
    written
}

/// A sum of dollars. Less than a cent keeps its digits, so that it does not
/// read as nothing.
pub(super) fn money(value: f64) -> String {
    match value {
        v if v > 0.0 && v < 0.01 => format!("${v:.4}"),
        v if v.fract() == 0.0 => format!("${}", count(v)),
        v => format!("${v:.2}"),
    }
}

/// `money`, and what is missing from it.
pub(super) fn cost(cost: &Cost) -> String {
    match cost {
        Cost::Partial(usd) => format!("{} (partial)", money(*usd)),
        Cost::Full(usd) => money(*usd),
        without_a_sum => without_a_sum.to_string(),
    }
}

/// The cost of everything in a window; `-` when it was not read.
pub(super) fn sum(total: Option<&Total>) -> String {
    let Some(total) = total else {
        return "-".to_string();
    };
    match (&total.cost, total.uncounted) {
        (Cost::None, 0) => money(0.0),
        (Cost::None, _) => "unknown".to_string(),
        // More was spent than that.
        (Cost::Full(usd), 1..) => cost(&Cost::Partial(*usd)),
        (known, _) => cost(known),
    }
}

/// Said once below figures that hold a partial cost.
pub(super) fn partial_note() -> Markup {
    html! {
        p class="muted" {
            "Partial: some requests had no price set, so more was spent than is shown."
        }
    }
}

/// `at` as the pages carry a time for the script, in RFC 3339.
pub(super) fn stamp(at: SystemTime) -> String {
    calendar::rfc3339(at)
}

/// `at` in UTC to the minute, with its date only when that is not today's.
/// Both are RFC 3339.
pub(super) fn time(at: &str, now: &str) -> String {
    let (Some(date), Some(clock)) = (at.get(..10), at.get(11..16)) else {
        return at.to_string();
    };
    match now.get(..10) == Some(date) {
        true => format!("{clock} UTC"),
        false => format!("{date} {clock} UTC"),
    }
}

/// Until when the reached ones of `rules` refuse requests, in RFC 3339: the
/// end of the last of their windows, as `limits::check` tells a caller.
pub(super) fn refused_until(
    rules: &[LimitRule],
    scope: Scope,
    numbers: &Numbers,
    now: SystemTime,
) -> Option<String> {
    let reached = rules
        .iter()
        .filter(|rule| Use::read(rule, scope, numbers).reached);
    reached
        .map(|rule| window_end(rule.window, now))
        .max()
        .map(stamp)
}

fn amount(metric: Metric, value: f64) -> String {
    match metric {
        Metric::CostUsd => money(value),
        _ if value.fract() == 0.0 => count(value),
        _ => value.to_string(),
    }
}

/// The use of one rule, `-` when it could not be read, and `unknown` when no
/// request that it is about could be counted.
pub(super) struct Use {
    pub used: String,
    pub ceiling: String,
    /// `requests today`
    pub of: String,
    /// `cost this month`
    pub limit: String,
    /// How full, in percent up to 100; `None` when that is not known.
    pub percent: Option<f64>,
    /// Whether it refuses requests.
    pub reached: bool,
    /// Whether some of the cost had no price.
    pub partial: bool,
    /// A cost that no request had a price for, so that there is no sum.
    pub unpriced: bool,
}

impl Use {
    pub fn read(rule: &LimitRule, scope: Scope, numbers: &Numbers) -> Use {
        let used = numbers.used(scope, rule.window, rule.metric);
        let cost = (rule.metric == Metric::CostUsd).then(|| numbers.cost(scope, rule.window));
        // Nothing is in the sum, but not because nothing was used.
        let uncounted = numbers.uncounted(scope, rule.window);
        let unknown = match rule.metric {
            Metric::Requests => false,
            Metric::Tokens => used == Some(0.0) && uncounted.tokens > 0,
            Metric::CostUsd => matches!(cost, Some(Cost::None)) && uncounted.cost > 0,
        };
        let shown = match used {
            None => "-".to_string(),
            Some(_) if unknown => "unknown".to_string(),
            Some(used) => amount(rule.metric, used),
        };
        let unit = match rule.metric {
            Metric::Requests => "requests ",
            Metric::Tokens => "tokens ",
            Metric::CostUsd => "",
        };
        let window = match rule.window {
            Window::Day => "today",
            Window::Week => "this week",
            Window::Month => "this month",
        };
        let ceiling = amount(rule.metric, rule.ceiling);
        // A sum that lacks prices is not what was spent, and says so.
        let unpriced = matches!(cost, Some(Cost::Unpriced));
        let partial = matches!(cost, Some(Cost::Partial(_)));
        let limit = match rule.metric {
            Metric::CostUsd => format!("cost {window}"),
            _ => format!("{unit}{window}"),
        };
        let of = match cost {
            Some(Cost::Unpriced) => format!("limit {ceiling} {window}"),
            Some(Cost::Partial(_)) => format!("{window} (partial)"),
            _ => format!("{unit}{window}"),
        };
        Use {
            used: shown,
            ceiling,
            of,
            limit,
            reached: used.is_some_and(|used| used >= rule.ceiling),
            partial,
            percent: used
                .filter(|_| !unknown)
                .map(|used| (used / rule.ceiling * 100.0).min(100.0)),
            unpriced,
        }
    }

    /// What `of` follows: `312 of 500`.
    pub fn figure(&self) -> String {
        match self.unpriced {
            true => "no price set,".to_string(),
            false => format!("{} of {}", self.used, self.ceiling),
        }
    }
}

/// A bar, red when full. Its text says what it shows, so without a `label` it
/// is hidden from readers.
pub(super) fn bar(percent: f64, label: Option<&str>) -> Markup {
    let fill = if percent >= 100.0 {
        "fill full"
    } else {
        "fill"
    };
    html! {
        svg class="bar" width="100%" height="100%"
            role=[label.map(|_| "img")] aria-label=[label]
            aria-hidden=[label.is_none().then_some("true")] {
            rect class="track" width="100%" height="100%" {}
            rect class=(fill) width=(format!("{percent:.1}%")) height="100%" {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_have_commas_and_a_small_cost_is_not_nothing() {
        let counts = [
            (0.0, "0"),
            (999.0, "999"),
            (1000.0, "1,000"),
            (1_234_567.0, "1,234,567"),
        ];
        for (value, shown) in counts {
            assert_eq!(count(value), shown);
        }
        let sums = [
            (0.0, "$0"),
            (0.0042, "$0.0042"),
            (3.2, "$3.20"),
            (20.0, "$20"),
            (1500.0, "$1,500"),
        ];
        assert_eq!(cost(&Cost::Partial(1.5)), "$1.50 (partial)");
        assert_eq!(cost(&Cost::Full(1.5)), "$1.50");
        assert_eq!(cost(&Cost::Unpriced), "no price set");
        for (value, shown) in sums {
            assert_eq!(money(value), shown);
        }
        assert_eq!(amount(Metric::Requests, 1.5), "1.5");
    }

    #[test]
    fn a_time_names_its_day_only_when_that_is_not_today() {
        let now = "2027-01-15T08:00:00Z";

        assert_eq!(time("2027-01-15T14:20:09Z", now), "14:20 UTC");
        assert_eq!(time("2027-01-16T00:05:00Z", now), "2027-01-16 00:05 UTC");
        assert_eq!(time("soon", now), "soon");
    }
}
