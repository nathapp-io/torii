//! What the check of a limit adds up: the sums that the database keeps for each
//! key and UTC day in `key_days`, so that it takes no longer the more requests
//! there were: all windows begin at midnight. Only `uncounted refuse` may be set
//! within a day, whose later rows are then read for as long as the window lasts. A trigger on the ledger keeps them, so that they also hold what
//! a version stores that does not know of them.
//!
//! The days that `since` does not cut are read from the sums, and the rest of
//! its own day from the ledger. Rows that are to be left out are in the sums of
//! their days, so what they added is taken off again.

use super::Scope;

/// As the steps of both schemas divide it.
pub(super) const DAY_MS: i64 = 86_400_000;

/// The sums of the three columns of `LIMIT_TOTALS`.
pub(super) const OF_TOTALS: &str = "requests, tokens, cost_picos";
/// The sums of the three columns of `UNCOUNTED`.
pub(super) const OF_UNCOUNTED: &str = "uncounted_tokens, uncounted_cost, unpriced";

/// How many scopes and start times one statement asks about. Each takes up to
/// three selects and five values, of which every SQLite takes 500 and 999.
pub(super) const PAIRS_AT_ONCE: usize = 120;

/// What differs between the databases. The uids to leave out are the first
/// value of the statement.
pub(super) struct Dialect {
    /// What a number of a value begins with.
    pub(super) parameter: char,
    /// The condition of a row that is not to be left out.
    pub(super) kept: &'static str,
    /// The ledger's rows that are, by the index of the uids.
    pub(super) left_out: &'static str,
    /// Sums up a column, as a floating-point number that is 0 for no rows.
    pub(super) sum: fn(&str) -> String,
}

/// One row of the statement's result.
pub(super) struct Part {
    /// Which of the pairs it is for.
    pub(super) of: i64,
    /// Whether it is to be taken off.
    pub(super) less: bool,
    pub(super) sums: [f64; 3],
}

/// The statement that reads the `days` of the sums, or the same three `rows` of
/// the ledger, for each scope and start time, and its values after the uids.
/// Its columns are those of `Part`. `except` is whether there are any uids.
pub(super) fn statement(
    dialect: &Dialect,
    of: &[(Scope, i64)],
    except: bool,
    days: &str,
    rows: &str,
) -> (String, Vec<i64>) {
    let mut values = Vec::new();
    let mut selects = Vec::new();
    let days: Vec<String> = days.split(", ").map(dialect.sum).collect();
    let days = days.join(", ");
    for (n, &(scope, since)) in of.iter().enumerate() {
        let mut value = |value: i64| {
            values.push(value);
            format!("{}{}", dialect.parameter, values.len() + 1)
        };
        // The first day that `since` does not cut.
        let day = since / DAY_MS + i64::from(since % DAY_MS > 0);
        let whole = day.saturating_mul(DAY_MS);
        let (of_scope, id) = scope.condition("?");
        let of_scope = of_scope.replace('?', &value(id));
        let from = value(day);
        selects.push(format!(
            "SELECT {days}, {n}, 0 FROM key_days l WHERE {of_scope} AND l.day >= {from}"
        ));
        if since < whole {
            let (from, to) = (value(since), value(whole));
            let kept = dialect.kept;
            selects.push(format!(
                "SELECT {rows}, {n}, 0 FROM ledger l
                 WHERE {of_scope} AND l.at >= {from} AND l.at < {to} AND {kept}"
            ));
        }
        if except {
            let from = value(whole);
            let left_out = dialect.left_out;
            selects.push(format!(
                "SELECT {rows}, {n}, 1 FROM {left_out} AND {of_scope} AND l.at >= {from}"
            ));
        }
    }
    (selects.join(" UNION ALL "), values)
}

/// The sums of each of `count` pairs.
pub(super) fn add_up(count: usize, parts: Vec<Part>) -> Vec<[f64; 3]> {
    (0..count)
        .map(|n| {
            let parts = parts.iter().filter(|part| part.of == n as i64);
            parts.fold([0.0; 3], |sums, part| {
                let sign = if part.less { -1.0 } else { 1.0 };
                std::array::from_fn(|at| sums[at] + sign * part.sums[at])
            })
        })
        // Costs that were added in another order may leave a little less.
        .map(|sums| sums.map(|sum: f64| sum.max(0.0)))
        .collect()
}

#[cfg(test)]
mod tests;
