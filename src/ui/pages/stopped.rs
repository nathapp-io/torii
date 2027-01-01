//! Best-effort stopped-state reads, used only by the homepage and project page.

use std::collections::HashMap;
use std::future::Future;

use maud::{Html as Markup, html};

use super::figures::{rules, time};
use super::layout::Listed;
use crate::admin::{self, ApiError, Uncounted};
use crate::limits::{Lacked, Metric};
use crate::store::Scope;
use crate::ui::numbers::WAIT;

pub(super) struct Stopped(Option<HashMap<Scope, admin::Stopped>>);

impl Stopped {
    pub async fn read(listed: &Listed) -> Self {
        Self::within(admin::stopped(
            &listed.state,
            &listed.keys,
            &listed.projects,
        ))
        .await
    }

    async fn within(
        lookup: impl Future<Output = Result<HashMap<Scope, admin::Stopped>, ApiError>>,
    ) -> Self {
        Self(
            tokio::time::timeout(WAIT, lookup)
                .await
                .ok()
                .and_then(Result::ok),
        )
    }

    pub fn of(&self, scope: Scope) -> Option<&admin::Stopped> {
        self.0.as_ref()?.get(&scope)
    }

    pub fn notice(&self) -> Markup {
        html! {
            @if self.0.is_none() {
                p class="notice" { "Usage could not be read, so stopped keys are not shown." }
            }
        }
    }
}

pub(super) fn words(stop: &admin::Stopped, now: &str) -> String {
    format!(
        "Stopped, refused until {}: {}",
        time(&stop.until, now),
        why(stop)
    )
}

/// What the request lacked that could not be counted.
pub(super) fn why(stop: &admin::Stopped) -> &'static str {
    match stop.lacked {
        Lacked::Usage => "a request reported no usage",
        Lacked::Price => "a request's model has no price",
    }
}

/// What lets `who`, a key or a project's keys, go on. `command` is given the
/// setting as its last word.
pub(super) fn recovery(who: &str, command: &str) -> Markup {
    let line = |words: &str, setting: &str| {
        let command = format!("{command} {setting}");
        html! {
            p class="recovery" {
                (words) " " code { (command) } " "
                button type="button" class="quiet" data-copy=(command) hidden
                    aria-label={ "Copy " (command) } { "Copy" }
                // Read out when the script writes there.
                span class="hidden" role="status" {}
            }
        }
    };
    html! {
        (line(&format!("Accept this use and let {who} go on:"), "refuse"))
        (line("To allow such use from now on:", "allow"))
    }
}

/// Beside limits unless a stopped state is already being shown.
pub(super) fn setting(setting: Uncounted, limits: &[String], shown_stopped: bool) -> Markup {
    let counted = rules(limits).is_some_and(|rules| {
        rules
            .iter()
            .any(|rule| matches!(rule.metric, Metric::Tokens | Metric::CostUsd))
    });
    html! {
        @if setting == Uncounted::Refuse && counted && !shown_stopped {
            p class="muted" { "Stops after a request that its limits cannot count." }
        }
    }
}

/// A cap of its own on requests under way, beside the limits.
pub(super) fn cap(cap: Option<u32>, at_most: &str) -> Markup {
    html! {
        @if let Some(cap) = cap {
            p class="muted" {
                (at_most) " " (cap) @if cap == 1 { " request" } @else { " requests" } " at a time"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_lookup_that_does_not_finish_is_bounded_and_said_to_be_missing() {
        let start = tokio::time::Instant::now();
        let stopped = Stopped::within(std::future::pending()).await;
        assert_eq!(start.elapsed(), WAIT);
        assert!(stopped.of(Scope::Key(1)).is_none());
        assert!(
            stopped
                .notice()
                .into_string()
                .contains("stopped keys are not shown")
        );
    }
}
