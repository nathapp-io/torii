//! Telling the operator what needs them, through a command of their choice. It
//! goes by what the first page of the web UI shows under "Needs attention".

mod accounts;
pub(crate) mod check;
mod look;
mod run;
mod watch;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use tokio::time::Instant;

use crate::AppState;
use crate::admin::ApiError;
use crate::calendar::rfc3339;
use crate::live::Live;
use look::Listed;
pub(crate) use run::Fault;
use watch::{News, Seen, Watch};

const LOOK_EVERY: Duration = Duration::from_secs(60);
/// Limits read the ledger, for which requests may wait meanwhile.
const LIMITS_EVERY: Duration = Duration::from_secs(5 * 60);
/// One that takes long is done less often: after this many times as long.
const REST_AFTER: u32 = 3000;
const LIMITS_AT_LEAST_EVERY: Duration = Duration::from_secs(3600);
/// How long the command may take.
const WITHIN: Duration = Duration::from_secs(10);
const HOUR: Duration = Duration::from_secs(3600);
/// How many are told in an hour. A broken database or network can raise many.
const AN_HOUR: usize = 20;
/// The event, and the id, of how many were not.
const HELD_BACK: &str = "held_back";

/// How soon a command that failed is run again; twice as long each further time.
const AGAIN_AFTER: Duration = LOOK_EVERY;
const AGAIN_AT_LEAST_EVERY: Duration = Duration::from_secs(15 * 60);
/// Enough to reach that.
const MOST_DOUBLED: u32 = 4;

/// Held while the command runs, so that it runs once at a time.
pub type Turn = tokio::sync::Mutex<()>;

/// What the command is given, as JSON. It holds names that the operator chose,
/// and nothing from a request; from a provider only how full a limit is, and
/// until when.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Alert {
    pub event: &'static str,
    /// A sentence for a person.
    pub text: String,
    /// In RFC 3339, set when it is told.
    pub time: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// As `torii key limit` takes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<String>,
}

impl Alert {
    fn new(event: &'static str, text: String) -> Alert {
        Alert {
            event,
            text,
            time: String::new(),
            provider: None,
            account: None,
            key: None,
            project: None,
            limit: None,
        }
    }

    fn of_provider(self, name: &str) -> Alert {
        Alert {
            provider: Some(name.to_string()),
            ..self
        }
    }
}

/// Runs the command with the alert, once no other one runs.
async fn tell(state: &AppState, command: &[String], mut alert: Alert) -> Result<(), Fault> {
    let _turn = state.alerts.lock().await;
    alert.time = rfc3339(state.clock.now());
    let input = serde_json::to_vec(&alert).unwrap_or_default();
    run::run(command, &input, WITHIN).await
}

/// Tells of nothing, to try the command. `None` when there is none.
pub(crate) async fn test(state: &AppState) -> Option<Result<(), Fault>> {
    let command = state.config.alerts.command.as_ref()?;
    let text = "This is a test of torii's alerts.".to_string();
    Some(tell(state, command, Alert::new("test", text)).await)
}

struct Waiting {
    /// Of the problem it is about.
    id: String,
    alert: Alert,
    /// Whether it waits since a command failed.
    tried: bool,
}

/// What was seen and told so far.
#[derive(Default)]
pub struct Alerting {
    /// The one in use; none while there are no alerts.
    command: Option<Vec<String>>,
    watch: Watch,
    limits_from: Option<SystemTime>,
    /// Those that were not tried yet come first.
    waiting: VecDeque<Waiting>,
    /// When something was told, in the last hour.
    told: VecDeque<SystemTime>,
    held_back: usize,
    /// How often the command has failed since it last worked.
    failures: u32,
    /// What it failed for is not tried before then.
    again_from: Option<SystemTime>,
}

impl Alerting {
    pub fn is_on(&self) -> bool {
        self.command.is_some()
    }

    /// Looks at what there is now, and tells what is new.
    pub async fn look(&mut self, state: &AppState) {
        let Some(command) = &state.config.alerts.command else {
            *self = Alerting::default();
            return;
        };
        if self.command.as_ref() != Some(command) {
            self.command = Some(command.clone());
            (self.failures, self.again_from) = (0, None);
        }
        self.see(state).await;
        self.tell(state, command).await;
    }

    /// What cannot be read is as it was; the store has logged why.
    async fn see(&mut self, state: &AppState) {
        let now = state.clock.now();
        let mut seen: Vec<Result<Seen, ApiError>> = Vec::new();
        seen.push(accounts::look(state).await);
        seen.push(look::unknown_keys(state).await);
        if let Ok(listed) = Listed::read(state).await {
            seen.push(Ok(look::expiries(&listed, now)));
            if self
                .limits_from
                .is_none_or(|from| is_due(from, now, LIMITS_AT_LEAST_EVERY))
            {
                let began = Instant::now();
                let percent = state.config.alerts.limit_percent;
                seen.push(look::limits(state, &listed, percent).await);
                let rest = began.elapsed().saturating_mul(REST_AFTER);
                let rest = rest.clamp(LIMITS_EVERY, LIMITS_AT_LEAST_EVERY);
                self.limits_from = now.checked_add(rest);
            }
        }
        for seen in seen.into_iter().flatten() {
            for news in self.watch.step(now, seen) {
                let (News::Tell(id, _) | News::Drop(id)) = &news;
                self.waiting.retain(|waiting| waiting.id != *id);
                if let News::Tell(id, alert) = news {
                    let tried = false;
                    let waiting = Waiting { id, alert, tried };
                    self.waiting.insert(self.untried(), waiting);
                }
            }
        }
    }

    fn untried(&self) -> usize {
        self.waiting.iter().take_while(|one| !one.tried).count()
    }

    async fn tell(&mut self, state: &AppState, command: &[String]) {
        let now = state.clock.now();
        while self
            .told
            .front()
            .is_some_and(|at| now.duration_since(*at).is_ok_and(|ago| ago >= HOUR) || *at > now)
        {
            self.told.pop_front();
        }
        if self.waiting.is_empty() {
            (self.failures, self.again_from) = (0, None);
        }
        if self.held_back > 0 && self.told.len() < AN_HOUR {
            self.wait_to_say_how_many();
        }
        // A new one may be of help now, and does not wait for the others.
        let waits = |from| !is_due(from, now, AGAIN_AT_LEAST_EVERY);
        if self.untried() == 0 && self.again_from.is_some_and(waits) {
            return;
        }
        while let Some(mut next) = self.waiting.pop_front() {
            if self.told.len() >= AN_HOUR {
                self.waiting.push_front(next);
                self.hold_back();
                return;
            }
            if next.id == HELD_BACK {
                let text = format!(
                    "{} more alerts were held back, as there were too many in an hour.",
                    self.held_back
                );
                next.alert = Alert::new(HELD_BACK, text);
            }
            if !self.run(state, command, next.alert.clone()).await {
                // Last, so that one that always fails does not hold up others.
                self.waiting.push_back(next);
                // They would most likely fail too, each after a while.
                self.waiting.iter_mut().for_each(|one| one.tried = true);
                return;
            }
            if next.id == HELD_BACK {
                self.held_back = 0;
            }
            self.watch.was_told(&next.id);
        }
    }

    /// Has the number of those held back be told after what waits already.
    fn wait_to_say_how_many(&mut self) {
        if !self.waiting.iter().any(|one| one.id == HELD_BACK) {
            self.waiting.push_back(Waiting {
                id: HELD_BACK.to_string(),
                alert: Alert::new(HELD_BACK, String::new()),
                tried: !self.waiting.is_empty(),
            });
        }
    }

    /// Lets go of all that waits, of which only the number will be told.
    fn hold_back(&mut self) {
        for one in self.waiting.drain(..).filter(|one| one.id != HELD_BACK) {
            self.watch.was_held_back(&one.id);
            self.held_back += 1;
        }
    }

    /// Whether the alert was told. If not, the next try waits, ever longer.
    async fn run(&mut self, state: &AppState, command: &[String], alert: Alert) -> bool {
        let event = alert.event;
        let now = state.clock.now();
        let Err(error) = tell(state, command, alert).await else {
            self.told.push_back(now);
            (self.failures, self.again_from) = (0, None);
            return true;
        };
        let rest = AGAIN_AFTER * 2u32.pow(self.failures.min(MOST_DOUBLED));
        let rest = rest.min(AGAIN_AT_LEAST_EVERY);
        self.failures += 1;
        self.again_from = now.checked_add(rest);
        let minutes = rest.as_secs() / 60;
        tracing::warn!(event, %error, again_in_minutes = minutes, "an alert was not told");
        false
    }
}

/// Also when the clock was set back, after which `from` may be far away.
fn is_due(from: SystemTime, now: SystemTime, at_least_every: Duration) -> bool {
    let ahead = from.duration_since(now).unwrap_or_default();
    ahead.is_zero() || ahead > at_least_every
}

/// Looks every minute, by the config in use then, until it is dropped.
pub(crate) async fn keep_looking(state: AppState, live: Arc<Live>) {
    let mut alerting = Alerting::default();
    loop {
        let state = AppState {
            config: live.current(),
            ..state.clone()
        };
        alerting.look(&state).await;
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_that_is_set_back_does_not_put_the_limits_off() {
        let now = SystemTime::UNIX_EPOCH + 1000 * HOUR;

        for (from, due) in [
            (now, true),
            (now - HOUR, true),
            (now + LIMITS_EVERY, false),
            (now + LIMITS_AT_LEAST_EVERY, false),
            (now + 5 * HOUR, true),
        ] {
            assert_eq!(is_due(from, now, LIMITS_AT_LEAST_EVERY), due, "{from:?}");
        }
    }
}
