//! How each account does: how often an attempt fails, and how soon a reply
//! starts.

use std::collections::BTreeMap;
use std::time::{Duration, UNIX_EPOCH};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Json;
use serde::{Deserialize, Serialize};

use super::ApiError;
use super::report::{DEFAULT_SINCE, SinceQuery, span};
use crate::AppState;
use crate::attempts::{Came, Counted};
use crate::hourly::KEPT;

/// What came of the attempts, by the kind of end.
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub attempts: u64,
    pub ok: u64,
    pub quota: u64,
    pub refused: u64,
    pub errors: u64,
    pub no_reply: u64,
    /// The provider took the request for a bad one.
    pub rejected: u64,
    /// The caller left before there was a reply.
    pub unanswered: u64,
    /// The share of all attempts that failed through the account or the
    /// provider: the four from `quota` to `no_reply`. `None` without attempts.
    pub failed_percent: Option<f64>,
    /// Half of the good replies started within this time, to about a tenth.
    pub usual_ms: Option<u64>,
    /// And 95 of 100 within this one.
    pub slow_ms: Option<u64>,
}

impl Health {
    /// The failed share as text. One that is not nothing does not read as it.
    pub(crate) fn failed(&self) -> String {
        match self.failed_percent {
            None => "-".to_string(),
            Some(percent) if percent > 0.0 && percent < 0.1 => "<0.1%".to_string(),
            Some(percent) => format!("{percent:.1}%"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AccountHealth {
    pub id: i64,
    pub name: String,
    #[serde(flatten)]
    pub health: Health,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderHealth {
    pub provider: String,
    /// Of all its accounts together.
    pub all: Health,
    /// In the order they are tried in.
    pub accounts: Vec<AccountHealth>,
}

pub(super) async fn list(
    State(state): State<AppState>,
    query: Result<Query<SinceQuery>, QueryRejection>,
) -> Result<Json<Vec<ProviderHealth>>, ApiError> {
    let Ok(Query(query)) = query else {
        return Err(ApiError::invalid("the query may hold `since` only"));
    };
    let span = span(query.since.as_deref().unwrap_or(DEFAULT_SINCE))?;
    if span > KEPT {
        return Err(ApiError::invalid(
            "`since` (--since) may go back at most 90 days, as older counts are not kept",
        ));
    }
    Ok(Json(health(&state, span).await?))
}

/// Of each account that is not deleted, from the hour that `span` before now is
/// in. One without attempts is there with none.
pub(crate) async fn health(
    state: &AppState,
    span: Duration,
) -> Result<Vec<ProviderHealth>, ApiError> {
    let since = state.clock.now().checked_sub(span).unwrap_or(UNIX_EPOCH);
    let mut sums: BTreeMap<i64, Sum> = BTreeMap::new();
    for counted in state.attempts.since(&state.store, since).await? {
        sums.entry(counted.account_id).or_default().add(&counted);
    }
    let mut providers: Vec<(ProviderHealth, Sum)> = Vec::new();
    // By provider, and in the order of their turns.
    for account in state.store.list_accounts(None).await? {
        let sum = sums.remove(&account.id).unwrap_or_default();
        let same = |(last, _): &(ProviderHealth, Sum)| last.provider == account.provider;
        if !providers.last().is_some_and(same) {
            let new = ProviderHealth {
                provider: account.provider,
                all: Health::default(),
                accounts: Vec::new(),
            };
            providers.push((new, Sum::default()));
        }
        if let Some((provider, all)) = providers.last_mut() {
            all.join(&sum);
            provider.accounts.push(AccountHealth {
                id: account.id,
                name: account.name,
                health: sum.health(),
            });
        }
    }
    let whole = providers.into_iter().map(|(provider, all)| ProviderHealth {
        all: all.health(),
        ..provider
    });
    Ok(whole.collect())
}

#[derive(Default)]
struct Sum {
    came: BTreeMap<Came, u64>,
    /// How many good replies started after each time.
    times: BTreeMap<Duration, u64>,
}

impl Sum {
    fn add(&mut self, counted: &Counted) {
        *self.came.entry(counted.came).or_default() += counted.count;
        if let Some(took) = counted.took {
            *self.times.entry(took).or_default() += counted.count;
        }
    }

    fn join(&mut self, other: &Sum) {
        for (came, count) in &other.came {
            *self.came.entry(*came).or_default() += count;
        }
        for (took, count) in &other.times {
            *self.times.entry(*took).or_default() += count;
        }
    }

    fn health(&self) -> Health {
        let of = |came| self.came.get(&came).copied().unwrap_or_default();
        let attempts: u64 = self.came.values().sum();
        let failed = [Came::Quota, Came::Refused, Came::Error, Came::NoReply].map(of);
        let failed: u64 = failed.iter().sum();
        Health {
            attempts,
            ok: of(Came::Ok),
            quota: of(Came::Quota),
            refused: of(Came::Refused),
            errors: of(Came::Error),
            no_reply: of(Came::NoReply),
            rejected: of(Came::Rejected),
            unanswered: of(Came::Unanswered),
            failed_percent: (attempts > 0).then_some(failed as f64 / attempts as f64 * 100.0),
            usual_ms: self.within(50),
            slow_ms: self.within(95),
        }
    }

    /// The time within which `percent` of the good replies started.
    fn within(&self, percent: u64) -> Option<u64> {
        let all: u64 = self.times.values().sum();
        let mut before = 0;
        let found = self.times.iter().find(|(_, count)| {
            before += **count;
            before * 100 >= all * percent
        });
        found.map(|(took, _)| (took.as_secs_f64() * 1000.0).round() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(times: &[(u64, u64)]) -> Sum {
        let mut sum = Sum::default();
        for &(millis, count) in times {
            sum.add(&Counted {
                account_id: 1,
                came: Came::Ok,
                took: Some(Duration::from_millis(millis)),
                count,
            });
        }
        sum
    }

    #[test]
    fn a_few_slow_ones_show_in_the_slow_time_only() {
        let health = sum(&[(100, 90), (9000, 10)]).health();
        assert_eq!((health.usual_ms, health.slow_ms), (Some(100), Some(9000)));
        let health = sum(&[(100, 95), (9000, 5)]).health();
        assert_eq!((health.usual_ms, health.slow_ms), (Some(100), Some(100)));
        let health = sum(&[(700, 1)]).health();
        assert_eq!((health.usual_ms, health.slow_ms), (Some(700), Some(700)));
    }

    #[test]
    fn nothing_is_known_without_attempts() {
        let health = Sum::default().health();
        assert_eq!(health, Health::default());
        assert_eq!(health.failed_percent, None);
    }
}
