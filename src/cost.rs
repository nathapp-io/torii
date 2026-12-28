//! How the cost of a group of requests is shown: a sum that lacks prices must
//! not read as what was spent.

use std::fmt;

pub(crate) enum Cost {
    /// Nothing to work a cost out from.
    None,
    /// No request with token counts has a cost.
    Unpriced,
    /// Some have none, so this is less than was used.
    Partial(f64),
    Full(f64),
}

impl Cost {
    /// `counted` is the requests with a token count, `unpriced` those of them
    /// with no cost.
    pub(crate) fn of(cost_usd: f64, counted: u64, unpriced: u64) -> Cost {
        match unpriced {
            0 if counted == 0 && cost_usd == 0.0 => Cost::None,
            0 => Cost::Full(cost_usd),
            _ if unpriced >= counted && cost_usd == 0.0 => Cost::Unpriced,
            _ => Cost::Partial(cost_usd),
        }
    }
}

impl fmt::Display for Cost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Cost::None => f.write_str("-"),
            Cost::Unpriced => f.write_str("no price set"),
            Cost::Partial(usd) => write!(f, "{usd:.4} (partial)"),
            Cost::Full(usd) => write!(f, "{usd:.4}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cost_never_hides_a_missing_price() {
        let cases = [
            ((0.0, 0, 0), "-"),
            ((0.0, 3, 3), "no price set"),
            ((1.5, 3, 1), "1.5000 (partial)"),
            ((1.5, 3, 0), "1.5000"),
            ((0.0, 3, 0), "0.0000"),
            // A stored cost is shown, whatever counts came with it.
            ((1.5, 0, 0), "1.5000"),
            ((1.5, 3, 3), "1.5000 (partial)"),
            // One of them is priced, at nothing.
            ((0.0, 3, 2), "0.0000 (partial)"),
        ];

        for ((cost_usd, counted, unpriced), shown) in cases {
            let cost = Cost::of(cost_usd, counted, unpriced);

            assert_eq!(cost.to_string(), shown, "{cost_usd} {counted} {unpriced}");
        }
    }
}
