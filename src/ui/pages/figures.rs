//! How counts, limits and their bars are written.

use maud::{Html as Markup, html};

use crate::cost::Cost;
use crate::limits::{LimitRule, Metric, Window, parse_rule};
use crate::store::Scope;
use crate::ui::numbers::Numbers;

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
fn money(value: f64) -> String {
    match value {
        v if v > 0.0 && v < 0.01 => format!("${v:.4}"),
        v if v.fract() == 0.0 => format!("${}", count(v)),
        v => format!("${v:.2}"),
    }
}

fn amount(metric: Metric, value: f64) -> String {
    match metric {
        Metric::CostUsd => money(value),
        _ if value.fract() == 0.0 => count(value),
        _ => value.to_string(),
    }
}

/// The use of one rule, `-` when it could not be read.
pub(super) struct Use {
    pub used: String,
    pub ceiling: String,
    /// `requests today`
    pub of: String,
    /// How full, in percent up to 100.
    pub percent: Option<f64>,
    /// A cost that no request had a price for, so that there is no sum.
    pub unpriced: bool,
}

impl Use {
    pub fn read(rule: &LimitRule, scope: Scope, numbers: &Numbers) -> Use {
        let used = numbers.used(scope, rule.window, rule.metric);
        let cost = (rule.metric == Metric::CostUsd).then(|| numbers.cost(scope, rule.window));
        let shown = used.map_or("-".to_string(), |used| amount(rule.metric, used));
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
        let of = match cost {
            Some(Cost::Unpriced) => format!("limit {ceiling} {window}"),
            Some(Cost::Partial(_)) => format!("{window} (partial)"),
            _ => format!("{unit}{window}"),
        };
        Use {
            used: shown,
            ceiling,
            of,
            percent: used.map(|used| (used / rule.ceiling * 100.0).min(100.0)),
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
        for (value, shown) in sums {
            assert_eq!(money(value), shown);
        }
        assert_eq!(amount(Metric::Requests, 1.5), "1.5");
    }
}
