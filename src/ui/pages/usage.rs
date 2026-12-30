//! Usage totals of everything, grouped as asked for.

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::html;
use serde::Deserialize;

use super::chart::{SHOWN, Shown, chart};
use super::layout::{Current, Listed, View, as_of, page};
use super::refused;
use super::tables::{RANGES, choice, range, usage};
use crate::admin;
use crate::store::GroupBy;
use crate::ui::App;
use crate::ui::signed_in::SignedIn;

/// The groupings offered, the first of them when none is asked for.
const GROUPS: [(&str, &str, GroupBy); 6] = [
    ("project", "Project", GroupBy::Project),
    ("key", "Key", GroupBy::Key),
    ("provider", "Provider", GroupBy::Provider),
    ("account", "Account", GroupBy::Account),
    ("model", "Model", GroupBy::Model),
    ("tag", "Tag", GroupBy::Tag),
];

#[derive(Deserialize)]
pub(in crate::ui) struct Asked {
    by: Option<String>,
    since: Option<String>,
    show: Option<String>,
}

pub(in crate::ui) async fn totals(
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
    let group = GROUPS
        .iter()
        .find(|group| Some(group.0) == asked.by.as_deref());
    let &(by, name, group_by) = group.unwrap_or(&GROUPS[0]);
    let range = range(asked.since.as_deref());
    let since = range.value;
    let (show, shown) = Shown::asked(asked.show.as_deref());
    // The report is what the page is for, so it is waited for to its end.
    let (numbers, history) = tokio::join!(
        listed.numbers(&app),
        admin::usage_history(&listed.state, group_by, None, range.step, range.steps),
    );
    let view = View::new(&signed, &listed, &numbers, Current::Usage);
    let base = view.base;
    // Each choice leaves the others as they are.
    let to = |by: &str, since: &str, show: &str| {
        format!("{base}/usage?by={by}&since={since}&show={show}")
    };
    let groups: Vec<_> = GROUPS
        .iter()
        .map(|(value, words, _)| (*value, *words, to(value, since, show)))
        .collect();
    let ranges: Vec<_> = RANGES
        .iter()
        .map(|range| (range.value, range.words, to(by, range.value, show)))
        .collect();
    let shows: Vec<_> = SHOWN
        .iter()
        .map(|(value, words, _)| (*value, *words, to(by, since, value)))
        .collect();
    let status = history
        .as_ref()
        .err()
        .map_or(StatusCode::OK, |e| e.status());
    let body = html! {
        h1 { "Usage" }
        div class="heading" {
            (choice("Grouped by", by, &groups))
            (choice("Time range", since, &ranges))
        }
        @match &history {
            Ok(history) => {
                @if !history.groups.is_empty() { (chart(history, range, shown, &shows)) }
                section { (usage("Usage", name, history, range, shown, true)) }
            }
            Err(error) => p class="notice" { (error.message()) },
        }
        (as_of(&view))
    };
    (status, page(&view, "Usage", body)).into_response()
}
