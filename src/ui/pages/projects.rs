//! All projects.

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use maud::{Html as Markup, html};

use super::attention::attention;
use super::figures::{Use, partial_note, refused_until, rules};
use super::layout::{Current, Listed, View, as_of, page};
use super::refusals::Refusals;
use super::stopped::{self, Stopped};
use super::tables::{table, text};
use super::times::LastUse;
use super::totals::totals;
use crate::admin::{self, ProjectInfo};
use crate::store::Scope;
use crate::ui::App;
use crate::ui::numbers::WAIT;
use crate::ui::signed_in::SignedIn;

pub(in crate::ui) async fn all(signed: SignedIn, State(app): State<App>) -> Response {
    let listed = match Listed::read(&app).await {
        Ok(listed) => listed,
        Err(refused) => return refused,
    };
    // Side by side, so that a slow database is waited for once.
    let (numbers, month, accounts, stopped, last, refused) = tokio::join!(
        listed.numbers(&app),
        listed.month(&app),
        tokio::time::timeout(WAIT, admin::accounts(&listed.state)),
        Stopped::read(&listed),
        LastUse::read(&listed),
        Refusals::read(&listed),
    );
    let view = View::new(&signed, &listed, &numbers, Current::AllProjects).with_stopped(&stopped);
    let body = html! {
        div class="heading" {
            h1 { "Projects" }
            a class="button" href={ (view.base) "/new-project" } { "New project" }
        }
        (totals(&view, &month, &refused, accounts.as_ref().ok().and_then(|read| read.as_deref().ok())))
        (stopped.notice())
        @match &accounts {
            Ok(Ok(accounts)) => (attention(&view, accounts, &last, &refused)),
            _ => p class="notice" { "The accounts could not be read." },
        }
        (projects(&view, &refused))
        @if listed.keys.is_empty() {
            p class="empty" { "No key yet. Open a project and choose " strong { "New key" } "." }
        }
        (as_of(&view))
    };
    page(&view, "Projects", body).into_response()
}

fn projects(view: &View, refused_today: &Refusals) -> Markup {
    let now = view.listed.state.clock.now();
    let rows = view.listed.projects.iter().map(|project| {
        let scope = Scope::Project(project.id);
        let limits = rules(&project.limits).unwrap_or_default();
        let refused = refused_until(&limits, scope, view.numbers, now).is_some();
        let name = html! {
            a class="row-link" href={ (view.base) "/projects/" (project.name) } {
                (project.name)
            }
            @if !project.enabled {
                " " span class="off" { "disabled" }
            } @else if refused {
                " " span class="reached" { "limit reached" }
            }
        };
        vec![
            name,
            text(project.keys),
            html! { (view.today(scope)) (refused_today.of_project(view, &project.name)) },
            shared(view, project),
        ]
    });
    let columns = ["Name", "Keys", "Requests today", "Shared limit"];
    let partial = view.listed.projects.iter().any(|project| {
        let limits = rules(&project.limits).unwrap_or_default();
        let scope = Scope::Project(project.id);
        limits
            .iter()
            .any(|rule| Use::read(rule, scope, view.numbers).partial)
    });
    html! {
        (table("All projects", &columns, rows.collect()))
        @if partial { (partial_note()) }
    }
}

fn shared(view: &View, project: &ProjectInfo) -> Markup {
    let scope = Scope::Project(project.id);
    html! {
        (stopped::cap(project.parallel, "at most"))
        (stopped::setting(project.uncounted, &project.limits,
            project.enabled && view.stopped_until(scope).is_some()
                && refused_until(&rules(&project.limits).unwrap_or_default(), scope,
                    view.numbers, view.listed.state.clock.now()).is_none()))
        @match rules(&project.limits) {
            None => "unreadable",
            Some(limits) if limits.is_empty() => {
                @if project.parallel.is_none() { "none" }
            }
            Some(limits) => {
                @for rule in &limits {
                    @let used = Use::read(rule, scope, view.numbers);
                    span class="limit-line" { (used.figure()) " " (used.of) }
                }
            }
        }
    }
}
