//! How each account does.

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::{Html as Markup, html};
use serde::Deserialize;

use super::figures::count;
use super::layout::{Current, Listed, View, as_of, page};
use super::refused;
use super::requests::took;
use super::tables::{RANGES, choice, range, text, totalled};
use crate::admin::{self, Health, ProviderHealth};
use crate::ui::App;
use crate::ui::signed_in::SignedIn;

#[derive(Deserialize)]
pub(in crate::ui) struct Asked {
    since: Option<String>,
}

pub(in crate::ui) async fn accounts(
    signed: SignedIn,
    State(app): State<App>,
    query: Result<Query<Asked>, QueryRejection>,
) -> Response {
    let Ok(Query(asked)) = query else {
        return refused(StatusCode::BAD_REQUEST).into_response();
    };
    let listed = match Listed::read(&app).await {
        Ok(listed) => listed,
        Err(refused) => return refused,
    };
    let range = range(asked.since.as_deref());
    let (numbers, health) = tokio::join!(
        listed.numbers(&app),
        admin::health(&listed.state, range.span()),
    );
    let view = View::new(&signed, &listed, &numbers, Current::Health);
    let status = health
        .as_ref()
        .err()
        .map_or(StatusCode::OK, |error| error.status());
    let base = view.base;
    let ranges = RANGES
        .iter()
        .map(|range| {
            let href = format!("{base}/health?since={}", range.value);
            (range.value, range.words, href)
        })
        .collect::<Vec<_>>();
    let body = html! {
        h1 { "Health" }
        div class="heading" { (choice("Time range", range.value, &ranges)) }
        @match &health {
            Ok(providers) => (shown(providers)),
            Err(error) => p class="notice" { (error.message()) },
        }
        (as_of(&view))
    };
    (status, page(&view, "Health", body)).into_response()
}

fn shown(providers: &[ProviderHealth]) -> Markup {
    html! {
        @if providers.is_empty() {
            p class="empty" { "There are no accounts." }
        }
        @for provider in providers {
            section {
                h2 { (provider.provider) }
                (accounts_of(provider))
            }
        }
        p class="muted" {
            "Every request sent to an account counts, also when it failed and another account "
            "served it. Requests that the provider rejected and callers that left are named but "
            "not counted as failed. The times are until a good reply starts: half of them are as "
            "fast as the usual one, and 95 of 100 as the slow one."
        }
    }
}

fn accounts_of(provider: &ProviderHealth) -> Markup {
    let columns = [
        "Account",
        "Attempts",
        "Failed",
        "What went wrong",
        "Usual",
        "Slow",
    ];
    let accounts = provider.accounts.iter();
    let rows = accounts.map(|one| row(&one.name, &one.health)).collect();
    // The total of one row is that row.
    let total = (provider.accounts.len() > 1).then(|| row("All", &provider.all));
    let label = format!("The accounts of {}", provider.provider);
    totalled(&label, &columns, rows, total)
}

fn row(name: &str, health: &Health) -> Vec<Markup> {
    let time = |millis: Option<u64>| text(millis.map_or("-".to_string(), took));
    let failed = health.failed_percent;
    vec![
        text(name),
        text(count(health.attempts as f64)),
        html! {
            span class=[failed.is_some_and(|percent| percent > 0.0).then_some("reached")] {
                (failed.map_or("-".to_string(), share))
            }
        },
        text(wrong(health)),
        time(health.usual_ms),
        time(health.slow_ms),
    ]
}

/// One that is not nothing does not read as nothing.
fn share(percent: f64) -> String {
    match percent {
        p if p > 0.0 && p < 0.1 => "<0.1%".to_string(),
        p => format!("{p:.1}%"),
    }
}

fn wrong(health: &Health) -> String {
    let kinds = [
        (health.quota, "out of quota"),
        (health.refused, "secret refused"),
        (health.errors, "provider error"),
        (health.no_reply, "no reply"),
        (health.rejected, "request rejected"),
        (health.unanswered, "caller left"),
    ];
    let named: Vec<String> = kinds
        .into_iter()
        .filter(|(number, _)| *number > 0)
        .map(|(number, words)| format!("{} {words}", count(number as f64)))
        .collect();
    match named.is_empty() {
        true => "-".to_string(),
        false => named.join(", "),
    }
}
