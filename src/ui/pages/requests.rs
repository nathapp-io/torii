//! Single requests, the newest first.

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::{Html as Markup, html};
use serde::Deserialize;

use super::figures::{count, money, stamp};
use super::layout::{Current, Listed, View, as_of, page};
use super::project::unknown;
use super::refused;
use super::tables::{RANGES, choice, range, table, text};
use crate::admin::{self, ProjectInfo, RequestInfo};
use crate::store::RequestOf;
use crate::ui::App;
use crate::ui::signed_in::SignedIn;

/// How many are shown. The command shows more.
const SHOWN: usize = 100;
const SHOWS: [(&str, &str); 2] = [("all", "All"), ("failed", "Failed")];

#[derive(Deserialize)]
pub(in crate::ui) struct Asked {
    project: Option<String>,
    since: Option<String>,
    show: Option<String>,
}

pub(in crate::ui) async fn latest(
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
    let project = match &asked.project {
        None => None,
        Some(name) => match listed.projects.iter().find(|one| one.name == *name) {
            Some(project) => Some(project),
            None => return unknown(&signed, &app, &listed).await,
        },
    };
    let range = range(asked.since.as_deref());
    let failed = asked.show.as_deref() == Some("failed");
    let of = project.map(|project| RequestOf::Project(project.id));
    // The list is what the page is for, so it is waited for to its end. One
    // more than is shown, to know whether there are more.
    let most = SHOWN as u32 + 1;
    let (numbers, requests) = tokio::join!(
        listed.numbers(&app),
        admin::requests(&listed.state, of, failed, range.span(), most),
    );
    let view = View::new(&signed, &listed, &numbers, Current::Requests);
    let status = requests
        .as_ref()
        .err()
        .map_or(StatusCode::OK, |error| error.status());
    let body = html! {
        (heading(&view, project, range.value, failed))
        @match &requests {
            Ok(requests) => (list(&view, requests, project.is_some(), failed)),
            Err(error) => p class="notice" { (error.message()) },
        }
        (as_of(&view))
    };
    (status, page(&view, "Requests", body)).into_response()
}

fn heading(view: &View, project: Option<&ProjectInfo>, since: &str, failed: bool) -> Markup {
    let base = view.base;
    let of = project.map_or_else(String::new, |project| format!("project={}&", project.name));
    // Each choice leaves the others as they are.
    let to = |since: &str, show: &str| format!("{base}/requests?{of}since={since}&show={show}");
    let show = SHOWS[usize::from(failed)].0;
    let shows = SHOWS.map(|(value, words)| (value, words, to(since, value)));
    let ranges = RANGES
        .iter()
        .map(|range| (range.value, range.words, to(range.value, show)));
    let ranges: Vec<_> = ranges.collect();
    html! {
        h1 { "Requests" }
        @if let Some(project) = project {
            p class="muted" {
                "Of the keys of "
                a href={ (base) "/projects/" (project.name) } { (project.name) }
                ". "
                a href={ (base) "/requests" } { "Show all projects" }
            }
        }
        div class="heading" {
            (choice("Which requests", show, &shows))
            (choice("Time range", since, &ranges))
        }
    }
}

fn list(view: &View, requests: &[RequestInfo], of_one: bool, failed: bool) -> Markup {
    let now = stamp(view.listed.state.clock.now());
    let shown = requests.iter().take(SHOWN);
    let rows: Vec<_> = shown.map(|request| row(request, &now, of_one)).collect();
    let columns = [
        "Time (UTC)",
        "Key",
        "Provider",
        "Model",
        "Status",
        "Tokens",
        "Cost",
        "Took",
    ];
    html! {
        section {
            @if rows.is_empty() {
                p class="empty" {
                    @if failed { "No failed request in this time." }
                    @else { "No request in this time." }
                }
            } @else {
                (table("Requests, the newest first", &columns, rows))
            }
            p class="muted" {
                @if requests.len() > SHOWN {
                    "Only the latest " (SHOWN) " are shown; "
                    code { "torii requests --last 1000" } " lists more. "
                }
                "A request that torii refused itself is not here: see "
                code { "torii refused" } "."
            }
        }
    }
}

fn row(request: &RequestInfo, now: &str, of_one: bool) -> Vec<Markup> {
    let known = |value: Option<String>| text(value.unwrap_or_else(|| "-".to_string()));
    let failed = request.status >= 400 || request.is_cut();
    vec![
        html! { span class="moment" data-utc=(request.at) { (moment(&request.at, now)) } },
        html! {
            (request.key)
            @if !of_one { " " span class="beside muted" { "in " (request.project) } }
        },
        html! {
            (request.provider)
            @if let Some(account) = &request.account {
                " " span class="beside muted" { (account) }
            }
        },
        known(request.model.clone()),
        html! {
            span class=[failed.then_some("reached")] {
                (request.status)
                @if request.is_cut() { " cut off" }
            }
        },
        known(request.tokens.map(|tokens| count(tokens as f64))),
        known(request.cost_usd.map(money)),
        text(took(request.latency_ms)),
    ]
}

/// To the second, with its date only when that is not today's. Both are RFC
/// 3339 in UTC, which the column's name says.
fn moment(at: &str, now: &str) -> String {
    let (Some(date), Some(clock)) = (at.get(..10), at.get(11..19)) else {
        return at.to_string();
    };
    match now.get(..10) == Some(date) {
        true => clock.to_string(),
        false => format!("{date} {clock}"),
    }
}

/// With a space that does not break, as the column is narrow.
pub(super) fn took(millis: u64) -> String {
    match millis {
        0..1000 => format!("{millis}\u{a0}ms"),
        _ => format!("{:.1}\u{a0}s", millis as f64 / 1000.0),
    }
}
