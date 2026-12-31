//! Best-effort stopped-state reads, used only by the homepage and project page.

use std::collections::HashMap;
use std::future::Future;

use maud::{Html as Markup, html};

use super::figures::{rules, time};
use super::layout::Listed;
use crate::admin::{self, ApiError, Uncounted};
use crate::limits::Metric;
use crate::store::Scope;
use crate::ui::numbers::WAIT;

pub(super) struct Stopped(Option<HashMap<Scope, String>>);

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
        lookup: impl Future<Output = Result<HashMap<Scope, String>, ApiError>>,
    ) -> Self {
        Self(
            tokio::time::timeout(WAIT, lookup)
                .await
                .ok()
                .and_then(Result::ok),
        )
    }

    pub fn until(&self, scope: Scope) -> Option<&str> {
        self.0.as_ref()?.get(&scope).map(String::as_str)
    }

    pub fn notice(&self) -> Markup {
        html! {
            @if self.0.is_none() {
                p class="notice" { "Usage could not be read, so stopped keys are not shown." }
            }
        }
    }
}

pub(super) fn words(until: &str, now: &str) -> String {
    format!(
        "Stopped, refused until {}: a request could not be counted",
        time(until, now)
    )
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
            p class="muted" { "Uncounted requests stop it." }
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
        assert!(stopped.until(Scope::Key(1)).is_none());
        assert!(
            stopped
                .notice()
                .into_string()
                .contains("stopped keys are not shown")
        );
    }
}
