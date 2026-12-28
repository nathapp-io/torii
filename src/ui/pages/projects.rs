//! All projects.

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use maud::{Html as Markup, html};

use super::figures::{Use, rules};
use super::layout::{Current, Listed, View, page};
use super::tables::{table, text};
use crate::admin::ProjectInfo;
use crate::store::Scope;
use crate::ui::App;
use crate::ui::signed_in::SignedIn;

pub(in crate::ui) async fn all(signed: SignedIn, State(app): State<App>) -> Response {
    let listed = match Listed::read(&app).await {
        Ok(listed) => listed,
        Err(refused) => return refused,
    };
    let numbers = listed.numbers(&app).await;
    let view = View::new(&signed, &listed, &numbers, Current::AllProjects);
    let body = html! {
        div class="heading" {
            h1 { "Projects" }
            a class="button" href={ (view.base) "/new-project" } { "New project" }
        }
        (projects(&view))
        @if listed.keys.is_empty() {
            p class="empty" { "No key yet. Open a project and choose " strong { "New key" } "." }
        }
    };
    page(&view, "Projects", body).into_response()
}

fn projects(view: &View) -> Markup {
    let rows = view.listed.projects.iter().map(|project| {
        let scope = Scope::Project(project.id);
        let name = html! {
            a class="row-link" href={ (view.base) "/projects/" (project.name) } {
                (project.name)
            }
            @if !project.enabled {
                " " span class="off" { "disabled" }
            }
        };
        vec![
            name,
            text(project.keys),
            text(view.today(scope)),
            shared(view, project),
        ]
    });
    let columns = ["Name", "Keys", "Requests today", "Shared limit"];
    table("All projects", &columns, rows.collect())
}

fn shared(view: &View, project: &ProjectInfo) -> Markup {
    let scope = Scope::Project(project.id);
    html! {
        @match rules(&project.limits) {
            None => "unreadable",
            Some(limits) if limits.is_empty() => "none",
            Some(limits) => {
                @for rule in &limits {
                    @let used = Use::read(rule, scope, view.numbers);
                    span class="limit-line" { (used.figure()) " " (used.of) }
                }
            }
        }
    }
}
