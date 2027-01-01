//! One project: its shared limits, its keys and what its models were used for.

use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::{Html as Markup, html};
use serde::Deserialize;

use super::chart::Shown;
use super::figures::{Use, bar, lacking_note, refused_until, rules, stamp, time};
use super::layout::{Current, Listed, View, as_of, page};
use super::refusals::Refusals;
use super::refused;
use super::stopped::{self, Stopped};
use super::tables::{
    ACTIONS, RANGES, Range, button, choice, link, named, range, styled_button, table, text, usage,
};
use super::times::{self, LastUse};
use crate::admin::{self, History, KeyInfo, ProjectInfo};
use crate::store::{DEFAULT_PROJECT, GroupBy, Scope};
use crate::ui::App;
use crate::ui::numbers::WAIT;
use crate::ui::signed_in::SignedIn;

#[derive(Deserialize)]
pub(in crate::ui) struct Since {
    since: Option<String>,
}

pub(in crate::ui) async fn one(
    signed: SignedIn,
    State(app): State<App>,
    path: Result<Path<(String, String)>, PathRejection>,
    query: Result<Query<Since>, QueryRejection>,
) -> Response {
    let Ok(Query(Since { since })) = query else {
        return refused(StatusCode::BAD_REQUEST).into_response();
    };
    let listed = match Listed::read(&app).await {
        Ok(listed) => listed,
        Err(refused) => return refused,
    };
    let name = path.ok().map(|Path((_, name))| name);
    let found = listed
        .projects
        .iter()
        .find(|project| Some(&project.name) == name.as_ref());
    let Some(project) = found else {
        return unknown(&signed, &app, &listed).await;
    };
    let range = range(since.as_deref());
    // Side by side, so that a slow database is waited for once.
    let (numbers, models, stopped, last, refused) = tokio::join!(
        listed.numbers(&app),
        tokio::time::timeout(
            WAIT,
            admin::usage_history(
                &listed.state,
                GroupBy::Model,
                Some(project.id),
                range.step,
                range.steps
            )
        ),
        Stopped::read(&listed),
        LastUse::read(&listed),
        Refusals::read(&listed),
    );
    let current = Current::Project(&project.name);
    let view = View::new(&signed, &listed, &numbers, current).with_stopped(&stopped);
    let models = match models {
        Ok(Ok(rows)) => Ok(rows),
        Ok(Err(error)) => Err(error.message().to_string()),
        Err(_) => Err("Usage could not be read in time.".to_string()),
    };
    let body = body(&view, project, range, models, (&last, &refused));
    page(&view, &project.name, body).into_response()
}

pub(super) async fn unknown(signed: &SignedIn, app: &App, listed: &Listed) -> Response {
    let numbers = listed.numbers(app).await;
    let view = View::new(signed, listed, &numbers, Current::Nothing);
    let body = html! {
        h1 { "Not found" }
        p { "There is no such project." }
    };
    (StatusCode::NOT_FOUND, page(&view, "Not found", body)).into_response()
}

fn body(
    view: &View,
    project: &ProjectInfo,
    range: &Range,
    models: Result<History, String>,
    beside: (&LastUse, &Refusals),
) -> Markup {
    let base = view.base;
    let ranges: Vec<_> = RANGES
        .iter()
        .map(|range| {
            let href = format!("{base}/projects/{}?since={}", project.name, range.value);
            (range.value, range.words, href)
        })
        .collect();
    html! {
        @if let Some(stopped) = view.stopped { (stopped.notice()) }
        (intro(view, project))
        (shared(view, project))
        section {
            div class="heading" {
                h2 { "Keys" }
                a class="button" href={ (base) "/projects/" (project.name) "/new-key" } {
                    "New key"
                }
            }
            (keys(view, project, beside))
        }
        section {
            div class="heading" {
                h2 { "Usage by model" }
                (choice("Time range", range.value, &ranges))
            }
            p {
                a href={ (base) "/requests?project=" (project.name) } { "Single requests of this project" }
            }
            @match &models {
                Ok(history) => {
                    (usage("Usage by model", "Model", history, range, Shown::Requests, false))
                }
                Err(why) => p class="notice" { (why) },
            }
        }
        (as_of(view))
    }
}

/// Edit, disable or enable, and delete where it can work.
fn actions(view: &View, project: &ProjectInfo) -> Markup {
    let name = project.name.as_str();
    let at = format!("{}/projects/{name}", view.base);
    html! {
        div class="actions" {
            a class="button plain" href={ (at) "/edit" } aria-label={ "Edit " (name) } { "Edit" }
            @if project.enabled {
                a class="button plain" href={ (at) "/disable" }
                    aria-label={ "Disable " (name) } { "Disable" }
            } @else {
                @let enable = format!("{at}/enable");
                (styled_button("plain", &view.token, &enable, "Enable", name, Some(project.id)))
            }
            @if name != DEFAULT_PROJECT && project.keys == 0 {
                a class="button plain" href={ (at) "/delete" }
                    aria-label={ "Delete " (name) } { "Delete" }
            }
        }
    }
}

/// The name, whether its keys work, and where they may go.
fn intro(view: &View, project: &ProjectInfo) -> Markup {
    let state = if project.enabled { "Enabled. " } else { "" };
    let now = view.listed.state.clock.now();
    let limits = rules(&project.limits).unwrap_or_default();
    let refused = refused_until(&limits, Scope::Project(project.id), view.numbers, now);
    html! {
        div class="intro" {
            div class="heading" {
                h1 { (project.name) }
                (actions(view, project))
            }
            @if !project.enabled {
                p class="notice" { "This project is disabled. None of its keys work." }
            } @else if let Some(until) = &refused {
                p class="notice stop" data-utc=(until) {
                    strong { "Limit reached." }
                    " Requests with this project's keys are refused until "
                    (time(until, &stamp(now))) "."
                }
            }
            @else if let Some(stop) = view.stop_of(Scope::Project(project.id)) {
                p class="notice stop" data-utc=(stop.until) {
                    strong { "Requests are stopped." }
                    " " (capital(stopped::why(stop))) ", so a shared limit cannot count it. "
                    "This project's keys are refused until "
                    (time(&stop.until, &stamp(now))) "."
                }
                (stopped::recovery("the project's keys",
                    &format!("torii project uncounted {}", project.name)))
            }
            p class="muted" { (state) "Providers: " (providers(&project.providers, "any")) }
            @if project.name != DEFAULT_PROJECT && project.keys > 0 {
                p class="muted" {
                    "This project cannot be deleted while it has keys. "
                    "Move or delete them first."
                }
            }
        }
    }
}

/// For the start of a sentence.
fn capital(words: &str) -> String {
    let (first, rest) = words.split_at(words.len().min(1));
    first.to_uppercase() + rest
}

fn providers(list: &Option<Vec<String>>, all: &str) -> String {
    list.as_ref()
        .map_or_else(|| all.to_string(), |list| list.join(", "))
}

/// The shared limits, large: they are what the page is opened for.
fn shared(view: &View, project: &ProjectInfo) -> Markup {
    let scope = Scope::Project(project.id);
    let keys = match project.keys {
        1 => "shared by 1 key".to_string(),
        keys => format!("shared by {keys} keys"),
    };
    html! {
        section class="shared" {
            h2 class="hidden" { "Shared limits" }
            (stopped::cap(project.parallel, "At most"))
            (stopped::setting(project.uncounted, &project.limits,
                project.enabled && view.stop_of(scope).is_some()
                    && refused_until(&rules(&project.limits).unwrap_or_default(), scope,
                        view.numbers, view.listed.state.clock.now()).is_none()))
            @match rules(&project.limits) {
                None => p class="notice" { "Shared limits are unreadable." },
                Some(limits) if limits.is_empty() => {
                    @if project.parallel.is_none() { p class="muted" { "No shared limit" } }
                }
                Some(limits) => {
                    @for rule in &limits {
                        @let used = Use::read(rule, scope, view.numbers);
                        div class="limit" {
                            p { strong { (used.figure()) } " " span { (used.of) ", " (keys) } }
                            @if let Some(percent) = used.percent {
                                (bar(percent, None))
                            }
                        }
                    }
                    @if limits.iter().any(|rule| Use::read(rule, scope, view.numbers).partial) {
                        (lacking_note())
                    }
                    p class="muted" {
                        "Limits count in UTC: a day starts at midnight, a week on Monday, "
                        "a month on the 1st."
                    }
                }
            }
        }
    }
}

/// `beside` is what is said with the requests of today.
fn keys(view: &View, project: &ProjectInfo, beside: (&LastUse, &Refusals)) -> Markup {
    let (last, refused) = beside;
    // A key with no list of its own goes where its project does.
    let all = match project.providers {
        Some(_) => "as the project",
        None => "any",
    };
    let keys = view.listed.keys.iter();
    let rows: Vec<_> = keys
        .filter(|key| key.project == project.name)
        .map(|key| {
            vec![
                named(&key.label, key.id),
                text(providers(&key.providers, all)),
                html! {
                    (view.today(Scope::Key(key.id)))
                    (times::last_use(view, last, key))
                    (refused.of_key(key.id))
                },
                own(view, key),
                key_state(view, project, key),
                key_actions(view, key),
            ]
        })
        .collect();
    if rows.is_empty() {
        return html! {
            p class="empty" {
                "No key in this project yet. Make one with " strong { "New key" } "."
            }
        };
    }
    let columns = ["Key", "Providers", "Today", "Own limits", "State", ACTIONS];
    let label = format!("Keys of {}", project.name);
    let mut keys = view.listed.keys.iter();
    let partial = keys.any(|key| {
        let limits = rules(&key.limits).unwrap_or_default();
        let lacks = |rule| Use::read(rule, Scope::Key(key.id), view.numbers).partial;
        key.project == project.name && limits.iter().any(lacks)
    });
    html! {
        (table(&label, &columns, rows))
        @if partial { (lacking_note()) }
    }
}

/// Whether requests with the key go through, as far as it is up to the key.
fn key_state(view: &View, project: &ProjectInfo, key: &KeyInfo) -> Markup {
    let at = view.listed.state.clock.now();
    let now = stamp(at);
    html! {
        @if !key.enabled {
            "Disabled"
        } @else if times::expired(key, at) {
            (times::ended(key, at))
        } @else if rules(&key.limits).is_none() {
            span class="reached" { "Limits unreadable, requests fail" }
        } @else if let Some(until) = view.key_refused_until(key) {
            // Of a disabled project it is refused after that time too.
            @if project.enabled {
                span class="reached" data-utc=(until) {
                    "Limit reached, refused until " (time(&until, &now))
                }
            } @else {
                span class="reached" { "Limit reached" }
            }
        } @else if let Some(stop) = view.stop_of(Scope::Key(key.id)) {
            @if project.enabled {
                span class="reached" data-utc=(stop.until) { (stopped::words(stop, &now)) }
                (stopped::recovery("the key", &format!("torii key uncounted {}", key.id)))
            } @else {
                span class="reached" { "Stopped: " (stopped::why(stop)) }
            }
        } @else {
            (times::enabled(key, at))
        }
    }
}

fn key_actions(view: &View, key: &KeyInfo) -> Markup {
    let at = format!("{}/keys/{}", view.base, key.id);
    let label = key.label.as_str();
    html! {
        (link(&format!("{at}/edit"), "Edit", label))
        (link(&format!("{at}/replace"), "Replace", label))
        @if key.enabled {
            (link(&format!("{at}/disable"), "Disable", label))
        } @else {
            (button(&view.token, &format!("{at}/enable"), "Enable", label))
        }
        (link(&format!("{at}/delete"), "Delete", label))
    }
}

/// A key's own limits and their use.
fn own(view: &View, key: &KeyInfo) -> Markup {
    let scope = Scope::Key(key.id);
    html! {
        (stopped::cap(key.parallel, "at most"))
        (stopped::setting(key.uncounted, &key.limits,
            key.enabled && view.stop_of(scope).is_some()
                && view.key_refused_until(key).is_none()))
        @match rules(&key.limits) {
            None => "unreadable",
            Some(limits) if limits.is_empty() => {
                @if key.parallel.is_none() { "none" }
            }
            Some(limits) => {
                @for rule in &limits {
                    @let used = Use::read(rule, scope, view.numbers);
                    span class="limit-line" {
                        (used.figure()) " " (used.of)
                        @if let Some(percent) = used.percent {
                            span class="small-bar" { (bar(percent, None)) }
                        }
                    }
                }
            }
        }
    }
}
