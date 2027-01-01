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
use watch::{Seen, Watch};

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

/// Held while the command runs, so that it runs once at a time.
pub type Turn = tokio::sync::Mutex<()>;

/// What the command is given, as JSON. It holds names that the operator chose,
/// and nothing from a request or a provider.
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
    alert: Alert,
    tried: bool,
}

/// What was seen and told so far.
#[derive(Default)]
pub struct Alerting {
    on: bool,
    watch: Watch,
    limits_from: Option<SystemTime>,
    waiting: VecDeque<Waiting>,
    /// When the command was run, in the last hour.
    runs: VecDeque<SystemTime>,
    held_back: usize,
}

impl Alerting {
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Looks at what there is now, and tells what is new.
    pub async fn look(&mut self, state: &AppState) {
        let Some(command) = &state.config.alerts.command else {
            *self = Alerting::default();
            return;
        };
        self.on = true;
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
            if self.limits_from.is_none_or(|from| is_due(from, now)) {
                let began = Instant::now();
                let percent = state.config.alerts.limit_percent;
                seen.push(look::limits(state, &listed, percent).await);
                let rest = began.elapsed().saturating_mul(REST_AFTER);
                let rest = rest.clamp(LIMITS_EVERY, LIMITS_AT_LEAST_EVERY);
                self.limits_from = now.checked_add(rest);
            }
        }
        for seen in seen.into_iter().flatten() {
            let new = self.watch.step(now, seen).into_iter();
            self.waiting.extend(new.map(|alert| Waiting {
                alert,
                tried: false,
            }));
        }
    }

    async fn tell(&mut self, state: &AppState, command: &[String]) {
        let now = state.clock.now();
        while self
            .runs
            .front()
            .is_some_and(|at| now.duration_since(*at).is_ok_and(|ago| ago >= HOUR) || *at > now)
        {
            self.runs.pop_front();
        }
        while self.waiting.len() > AN_HOUR.saturating_sub(self.runs.len()) {
            self.waiting.pop_back();
            self.held_back += 1;
        }
        while let Some(Waiting { alert, tried }) = self.waiting.pop_front() {
            self.runs.push_back(now);
            let event = alert.event;
            if let Err(error) = tell(state, command, alert.clone()).await {
                tracing::warn!(event, %error, again = !tried, "an alert was not told");
                if !tried {
                    self.waiting.push_front(Waiting { alert, tried: true });
                }
                // The others would most likely fail too, each after a while.
                return;
            }
        }
        if self.held_back > 0 && self.runs.len() < AN_HOUR {
            self.runs.push_back(now);
            let text = format!(
                "{} more alerts were held back, as there were too many in an hour.",
                self.held_back
            );
            match tell(state, command, Alert::new("held_back", text)).await {
                Ok(()) => self.held_back = 0,
                Err(error) => tracing::warn!(event = "held_back", %error, "an alert was not told"),
            }
        }
    }
}

/// Also when the clock was set back, after which `from` may be far away.
fn is_due(from: SystemTime, now: SystemTime) -> bool {
    let ahead = from.duration_since(now).unwrap_or_default();
    ahead.is_zero() || ahead > LIMITS_AT_LEAST_EVERY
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
            assert_eq!(is_due(from, now), due, "{from:?}");
        }
    }
}
