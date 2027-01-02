//! What a model costs.

use serde::Deserialize;

/// USD per million tokens.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    /// The input price where it is not given: a provider without a price for
    /// cache writes bills them as plain input.
    pub cache_write: Option<f64>,
    /// Other prices for long prompts, in any order.
    #[serde(default)]
    pub tiers: Vec<Tier>,
}

/// The prices of a whole request whose prompt has more than `above_tokens`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tier {
    pub above_tokens: u64,
    pub input: f64,
    pub output: f64,
    /// May be left out only where the model has none either.
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

/// The four prices that apply to one request.
pub struct Rates {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl Price {
    /// For a prompt of this many tokens, those from and to the cache included.
    pub fn rates(&self, prompt_tokens: u64) -> Rates {
        self.tiers
            .iter()
            .filter(|tier| prompt_tokens > tier.above_tokens)
            .max_by_key(|tier| tier.above_tokens)
            .map_or_else(|| self.base(), |tier| self.within(tier))
    }

    fn base(&self) -> Rates {
        Rates {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write.unwrap_or(self.input),
        }
    }

    /// The cache prices a tier leaves out are those of the model: none that
    /// passes `fault` has one above 0 then.
    fn within(&self, tier: &Tier) -> Rates {
        let cache_write = tier.cache_write.or(self.cache_write);
        Rates {
            input: tier.input,
            output: tier.output,
            cache_read: tier.cache_read.unwrap_or(0.0),
            cache_write: cache_write.unwrap_or(tier.input),
        }
    }

    /// Why it cannot be meant, if so.
    pub(super) fn fault(&self) -> Option<&'static str> {
        let rates = self.tiers.iter().map(|tier| self.within(tier));
        let mut rates = rates.chain([self.base()]);
        if !rates.all(|rates| rates.is_valid()) {
            return Some("must be finite and not negative");
        }
        // Taken as 0, it would make a longer prompt the cheaper one.
        let forgotten = self.tiers.iter().any(|tier| {
            (tier.cache_read.is_none() && self.cache_read > 0.0)
                || (tier.cache_write.is_none() && self.cache_write > Some(0.0))
        });
        if forgotten {
            return Some("must give the cache prices of the model again in each tier");
        }
        let mut sizes: Vec<u64> = self.tiers.iter().map(|tier| tier.above_tokens).collect();
        if sizes.contains(&0) {
            return Some("must have `above_tokens` of at least 1 in each tier");
        }
        sizes.sort_unstable();
        let repeated = sizes.windows(2).any(|pair| pair[0] == pair[1]);
        repeated.then_some("must have a different `above_tokens` in each tier")
    }
}

impl Rates {
    fn is_valid(&self) -> bool {
        [self.input, self.output, self.cache_read, self.cache_write]
            .iter()
            .all(|value| value.is_finite() && *value >= 0.0)
    }
}
