//! What every page is made in: for who is signed in a side list of the
//! projects with the page beside it, and else a small card in the middle.

use std::cmp::Ordering;
use std::sync::Arc;

use axum::extract::FromRef;
use axum::response::{Html, IntoResponse, Response};
use maud::{DOCTYPE, Html as Markup, html};

use super::figures::{Use, bar, count, refused_until, rules, stamp, time};
use crate::AppState;
use crate::admin::{self, ApiError, KeyInfo, ProjectInfo};
use crate::limits::{LimitRule, Metric, Window, window_end};
use crate::store::Scope;
use crate::ui::App;
use crate::ui::numbers::Numbers;
use crate::ui::signed_in::SignedIn;

/// The entry of the side list that is being shown.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Current<'a> {
    AllProjects,
    Project(&'a str),
    NewProject,
    Accounts,
    Health,
    Usage,
    Requests,
    /// A page that is none of them.
    Nothing,
}

/// What a signed-in page reads before its numbers.
pub(super) struct Listed {
    pub state: AppState,
    pub projects: Vec<ProjectInfo>,
    pub keys: Vec<KeyInfo>,
}

impl Listed {
    pub async fn read(app: &App) -> Result<Listed, Response> {
        let state = AppState::from_ref(&app.gateway);
        let listed = async {
            let projects = admin::projects(&state).await?;
            Ok::<_, ApiError>((projects, admin::keys(&state).await?))
        };
        match listed.await {
            Ok((projects, keys)) => Ok(Listed {
                state,
                projects,
                keys,
            }),
            Err(error) => Err(failed(&error)),
        }
    }

    pub async fn numbers(&self, app: &App) -> Arc<Numbers> {
        app.numbers.numbers(&self.state, self.windows()).await
    }

    /// Those of this month. When no limit counts in it they are read apart, so
    /// that a month that takes too long does not take the others with it.
    pub async fn month(&self, app: &App) -> Arc<Numbers> {
        match self.windows().contains(&Window::Month) {
            true => self.numbers(app).await,
            false => app.month.numbers(&self.state, vec![Window::Month]).await,
        }
    }

    /// `numbers` for a page that must not wait for them.
    pub fn numbers_at_hand(&self, app: &App) -> Arc<Numbers> {
        app.numbers.at_hand(self.state.clock.now())
    }

    /// Today, and every window that some limit counts in.
    fn windows(&self) -> Vec<Window> {
        let limits = self.projects.iter().map(|project| &project.limits);
        let limits = limits.chain(self.keys.iter().map(|key| &key.limits));
        let mut windows = vec![Window::Day];
        for rule in limits.filter_map(|texts| rules(texts)).flatten() {
            if !windows.contains(&rule.window) {
                windows.push(rule.window);
            }
        }
        windows
    }
}

/// Without the listings there is no side list to show.
fn failed(error: &ApiError) -> Response {
    let page = card("Not shown", html! { p { (error.message()) } });
    (error.status(), page).into_response()
}

/// What the side list is made from.
pub(super) struct View<'a> {
    /// `/s/<path>`
    pub base: &'a str,
    /// For the forms of one page: whichever is sent leads to a new page.
    pub token: String,
    /// What the change that led here had to say.
    notices: Vec<String>,
    pub listed: &'a Listed,
    pub numbers: &'a Numbers,
    pub stopped: Option<&'a super::stopped::Stopped>,
    current: Current<'a>,
}

impl<'a> View<'a> {
    pub fn new(
        signed: &'a SignedIn,
        listed: &'a Listed,
        numbers: &'a Numbers,
        current: Current<'a>,
    ) -> View<'a> {
        View {
            base: &signed.base,
            token: signed.sessions.form_token(&signed.session),
            notices: signed.sessions.take_notices(&signed.session),
            listed,
            numbers,
            stopped: None,
            current,
        }
    }

    pub fn with_stopped(mut self, stopped: &'a super::stopped::Stopped) -> Self {
        self.stopped = Some(stopped);
        self
    }

    pub fn stop_of(&self, scope: Scope) -> Option<&admin::Stopped> {
        self.stopped?.of(scope)
    }

    pub fn today(&self, scope: Scope) -> String {
        let used = self.numbers.used(scope, Window::Day, Metric::Requests);
        used.map_or("-".to_string(), count)
    }
}

impl View<'_> {
    /// Until when the key's own limits and then its project's refuse it, in
    /// RFC 3339; `None` when its own do not. RFC 3339 sorts by time.
    pub fn key_refused_until(&self, key: &KeyInfo) -> Option<String> {
        let now = self.listed.state.clock.now();
        let until = |limits: &[String], scope| {
            let limits = rules(limits).unwrap_or_default();
            refused_until(&limits, scope, self.numbers, now)
        };
        let own = until(&key.limits, Scope::Key(key.id))?;
        let shared = self
            .project_of(key)
            .and_then(|project| until(&project.limits, Scope::Project(project.id)));
        Some(shared.map_or(own.clone(), |shared| shared.max(own)))
    }

    pub fn project_of(&self, key: &KeyInfo) -> Option<&ProjectInfo> {
        let mut projects = self.listed.projects.iter();
        projects.find(|project| project.name == key.project)
    }
}

/// A signed-in page. The side list is in it twice: beside the page on a wide
/// screen, and under a menu on a narrow one.
pub(super) fn page(view: &View, title: &str, body: Markup) -> Html<String> {
    let inside = html! {
        a class="skip" href="#content" { "Skip to content" }
        header class="top" {
            (brand(view))
            details class="menu" {
                summary { "Menu" }
                div class="list" { (side_list(view)) }
            }
        }
        header class="side" {
            (brand(view))
            (side_list(view))
        }
        main id="content" {
            @if !view.notices.is_empty() {
                div class="notice" role="status" tabindex="-1" autofocus {
                    @for notice in &view.notices {
                        p { (notice) }
                    }
                }
            }
            (body)
        }
    };
    Html(document(title, "app", inside).into_string())
}

/// When the figures of a page were read. They do not change by themselves:
/// asking again and again would keep a forgotten page signed in.
pub(super) fn as_of(view: &View) -> Markup {
    let now = stamp(view.listed.state.clock.now());
    html! {
        p class="muted as-of" {
            span data-utc=(now) { "Figures as of " (time(&now, &now)) }
            " "
            a class="quiet" href="" { "Refresh" }
        }
    }
}

fn brand(view: &View) -> Markup {
    html! {
        a class="brand" href={ (view.base) "/" } { (mark()) "torii" }
    }
}

/// `aria-current` of an entry.
fn current(view: &View, entry: Current) -> Option<&'static str> {
    (view.current == entry).then_some("page")
}

fn side_list(view: &View) -> Markup {
    let base = view.base;
    html! {
        nav aria-label="Pages" {
            a href={ (base) "/" } aria-current=[current(view, Current::AllProjects)] {
                "All projects"
            }
            a href={ (base) "/accounts" } aria-current=[current(view, Current::Accounts)] {
                "Accounts"
            }
            a href={ (base) "/usage" } aria-current=[current(view, Current::Usage)] {
                "Usage"
            }
            a href={ (base) "/requests" } aria-current=[current(view, Current::Requests)] {
                "Requests"
            }
            a href={ (base) "/health" } aria-current=[current(view, Current::Health)] {
                "Health"
            }
        }
        nav aria-label="Projects" {
            p class="caption" { "Requests today" }
            @for project in &view.listed.projects {
                (entry(view, project))
            }
            a class="add" href={ (base) "/new-project" }
                aria-current=[current(view, Current::NewProject)] {
                "New project"
            }
        }
        form class="leave" method="post" action={ (base) "/sign-out" } {
            input type="hidden" name="token" value=(view.token);
            button type="submit" { "Sign out" }
        }
    }
}

/// The shared limit that an entry of the side list is about: of the reached
/// ones the one that refuses longest, else the fullest.
fn foremost(view: &View, project: &ProjectInfo) -> Option<(LimitRule, Use)> {
    let scope = Scope::Project(project.id);
    let now = view.listed.state.clock.now();
    let limits = rules(&project.limits).unwrap_or_default();
    let read = limits.into_iter().map(|rule| {
        let used = Use::read(&rule, scope, view.numbers);
        (rule, used)
    });
    let order = |(rule, used): &(LimitRule, Use)| {
        let ends = used.reached.then(|| window_end(rule.window, now));
        // The figure that is shown anyway wins a tie.
        (ends, used.percent.unwrap_or_default(), is_daily(rule))
    };
    // An empty bar would read as nothing spent.
    read.filter(|(_, used)| !used.unpriced && used.percent.is_some())
        .max_by(|one, other| {
            order(one)
                .partial_cmp(&order(other))
                .unwrap_or(Ordering::Equal)
        })
}

fn is_daily(rule: &LimitRule) -> bool {
    rule.window == Window::Day && rule.metric == Metric::Requests
}

/// A project of the side list: its requests today, and a bar for the foremost
/// of its shared limits, named unless it is of the figure beside it.
fn entry(view: &View, project: &ProjectInfo) -> Markup {
    let scope = Scope::Project(project.id);
    let limits = rules(&project.limits).unwrap_or_default();
    let foremost = foremost(view, project);
    let other = foremost.as_ref().is_some_and(|(rule, _)| !is_daily(rule));
    let daily = limits.iter().find(|rule| is_daily(rule) && !other);
    let shown = daily.map_or_else(
        || view.today(scope),
        |rule| {
            let today = Use::read(rule, scope, view.numbers);
            format!("{} / {}", today.used, today.ceiling)
        },
    );
    let name = project.name.as_str();
    html! {
        a class="project" href={ (view.base) "/projects/" (name) }
            aria-current=[current(view, Current::Project(name))] {
            span class="line" {
                span class="name" { (name) }
                " "
                span class="count" { (shown) }
            }
            @if !project.enabled {
                " " span class="note" { "disabled" }
            } @else if let Some((_, used)) = &foremost {
                (fullness(used, other))
            }
        }
    }
}

fn fullness(used: &Use, other: bool) -> Markup {
    let exact = used.percent.unwrap_or_default();
    // Rounded down, so that only a reached limit reads as 100%.
    let percent = exact.floor();
    let lacking = if used.partial { " (partial)" } else { "" };
    html! {
        @if used.reached {
            (bar(exact, None))
            " " span class="note reached" { "Limit reached: " (used.limit) (lacking) }
        } @else if other {
            (bar(exact, None))
            " " span class="note" { (percent) "% of " (used.limit) (lacking) }
        } @else {
            (bar(exact, Some(&format!("fullest limit {percent}% used{lacking}"))))
        }
    }
}

pub(super) fn card(title: &str, body: Markup) -> Html<String> {
    let inside = html! {
        main class="card" {
            p class="brand" { (mark()) "torii" }
            h1 { (title) }
            (body)
        }
    };
    Html(document(title, "lone", inside).into_string())
}

fn document(title: &str, kind: &str, body: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " - torii" }
                link rel="icon" type="image/svg+xml" href="/assets/icon.svg";
                link rel="stylesheet" href="/assets/app.css";
                script src="/assets/app.js" defer {}
            }
            body class=(kind) { (body) }
        }
    }
}

/// A gate: two beams on two posts.
fn mark() -> Markup {
    html! {
        svg class="mark" width="32" height="32" viewBox="0 0 32 32" aria-hidden="true" {
            path d="M2 4q14 4 28 0v5q-14 3-28 0z" {}
            rect x="5" y="13" width="22" height="3" {}
            rect x="8" y="9" width="4" height="21" {}
            rect x="20" y="9" width="4" height="21" {}
        }
    }
}
