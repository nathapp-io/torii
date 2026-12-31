//! How counts and sums of money are written.

use crate::limits::Metric;

/// A whole number with a comma at every thousand.
pub(crate) fn count(value: f64) -> String {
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
pub(crate) fn money(value: f64) -> String {
    match value {
        v if v > 0.0 && v < 0.01 => format!("${v:.4}"),
        v if v.fract() == 0.0 => format!("${}", count(v)),
        v => format!("${v:.2}"),
    }
}

pub(crate) fn amount(metric: Metric, value: f64) -> String {
    match metric {
        Metric::CostUsd => money(value),
        _ if value.fract() == 0.0 => count(value),
        _ => value.to_string(),
    }
}
