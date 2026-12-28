//! Changing a key: its label, project and providers, and its own limits.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use maud::{Html as Markup, html};

use super::fields::{self, Choice, Grid, value};
use super::keys::submit;
use super::seen;
use super::{Context, Named, Refusal, Sent, alert, is_gone, named, refused};
use crate::admin::{self, BY_UI, KeyEdit, KeyInfo};
use crate::ui::App;
use crate::ui::pages::layout::{Current, View};
use crate::ui::signed_in::{Form, SignedIn};

/// What the first form of a key's page shows.
struct Details {
    label: String,
    /// The id of the chosen project, as written: its name may go to another.
    project: String,
    choice: Choice,
}

impl Details {
    fn stored(ctx: &Context, key: &KeyInfo) -> Details {
        Details {
            label: key.label.clone(),
            project: project_of(ctx, key).map_or_else(String::new, |id| id.to_string()),
            choice: Choice::stored(&ctx.listed.state.config, &key.providers),
        }
    }

    fn sent(ctx: &Context, sent: &[(String, String)], key: &KeyInfo) -> Details {
        let text = |name, stored: &str| match value(sent, name).trim() {
            // Not in the form at all, so not changed.
            "" if !sent.iter().any(|(found, _)| found == name) => stored.to_string(),
            text => text.to_string(),
        };
        let stored = Details::stored(ctx, key);
        Details {
            label: text("label", &stored.label),
            project: text("project", &stored.project),
            choice: Choice::sent(sent),
        }
    }

    /// Only what differs from what is stored, so that the rest is not checked
    /// or written again. `None` when nothing does.
    fn edit(&self, ctx: &Context, key: &KeyInfo) -> Result<Option<KeyEdit>, Refusal> {
        let stored = Details::stored(ctx, key);
        let moved = self.project != stored.project;
        let mut edit = KeyEdit {
            label: (self.label != key.label).then(|| self.label.clone()),
            project: moved.then(|| self.chosen(ctx)).transpose()?,
            providers: None,
            all_providers: false,
        };
        let lost = fields::unreadable(&ctx.listed.state.config, &key.providers);
        if lost || self.choice.differs(&stored.choice) {
            edit.providers = self.choice.wanted(&stored.choice)?;
            edit.all_providers = edit.providers.is_none();
        }
        let same = edit.label.is_none()
            && edit.project.is_none()
            && edit.providers.is_none()
            && !edit.all_providers;
        Ok((!same).then_some(edit))
    }

    /// The name of the chosen project, which the change goes by.
    fn chosen(&self, ctx: &Context) -> Result<String, Refusal> {
        let mut projects = ctx.listed.projects.iter();
        let found = projects.find(|project| project.id.to_string() == self.project);
        found
            .map(|project| project.name.clone())
            .ok_or_else(|| Refusal {
                status: StatusCode::NOT_FOUND,
                message: "no such project".to_string(),
                field: Some("project".to_string()),
            })
    }
}

fn project_of(ctx: &Context, key: &KeyInfo) -> Option<i64> {
    ctx.project(Some(&key.project)).map(|project| project.id)
}

pub(super) async fn edit_form(signed: SignedIn, State(app): State<App>, path: Named) -> Response {
    let ctx = match Context::read(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let Some(key) = ctx.key(named(path).as_deref()) else {
        return ctx.gone("key").await;
    };
    stored_page(&ctx, key, None).await
}

/// Both forms of a key's page, told apart by `part`.
pub(super) async fn edit(
    signed: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(sent): Form<Sent>,
) -> Response {
    let ctx = match Context::change(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let Some(key) = ctx.key(named(path).as_deref()) else {
        return ctx.gone("key").await;
    };
    let limits = value(&sent, "part") == "limits";
    let stored = match limits {
        true => seen::limits(&key.limits),
        false => seen::key(&ctx.listed.state.config, key, project_of(&ctx, key)),
    };
    if value(&sent, seen::FIELD) != stored {
        return stored_page(&ctx, key, Some(Refusal::stale())).await;
    }
    if limits {
        return save_limits(&ctx, key, &sent).await;
    }
    save_details(&ctx, key, Details::sent(&ctx, &sent, key)).await
}

async fn save_details(ctx: &Context, key: &KeyInfo, details: Details) -> Response {
    let back = |project: &str| ctx.led_to(&format!("projects/{project}"), Vec::new());
    let refusal = match details.edit(ctx, key) {
        Ok(None) => return back(&key.project),
        Ok(Some(edit)) => {
            let project = edit.project.clone().unwrap_or_else(|| key.project.clone());
            match admin::edit_key(&ctx.listed.state, key.id, edit, BY_UI).await {
                Ok(()) => return back(&project),
                Err(error) if is_gone(&error, "key") => return ctx.gone("key").await,
                Err(error) => Refusal::of(&error),
            }
        }
        Err(refusal) => refusal,
    };
    let grid = Grid::stored(&key.limits).unwrap_or_default();
    edit_page(ctx, key, &details, &grid, Some(refusal)).await
}

async fn save_limits(ctx: &Context, key: &KeyInfo, sent: &Sent) -> Response {
    let grid = Grid::sent(sent);
    if let Err(refusal) = fields::removal(&grid, &key.limits, sent) {
        let details = Details::stored(ctx, key);
        return edit_page(ctx, key, &details, &grid, Some(refusal)).await;
    }
    let to = format!("projects/{}", key.project);
    if grid.same_as(&key.limits) {
        return ctx.led_to(&to, Vec::new());
    }
    let state = &ctx.listed.state;
    match admin::set_key_limits(state, key.id, &grid.texts(), BY_UI).await {
        Ok(warnings) => ctx.led_to(&to, warnings),
        Err(error) if is_gone(&error, "key") => ctx.gone("key").await,
        Err(error) => {
            let details = Details::stored(ctx, key);
            let refusal = refused(&error, &grid);
            edit_page(ctx, key, &details, &grid, Some(refusal)).await
        }
    }
}

/// The forms as what they change is stored.
async fn stored_page(ctx: &Context, key: &KeyInfo, refusal: Option<Refusal>) -> Response {
    let details = Details::stored(ctx, key);
    let grid = Grid::stored(&key.limits).unwrap_or_default();
    edit_page(ctx, key, &details, &grid, refusal).await
}

/// Both forms say what is stored as they show it, also after a refusal: what
/// was typed is then still a change of that.
async fn edit_page(
    ctx: &Context,
    key: &KeyInfo,
    details: &Details,
    grid: &Grid,
    refusal: Option<Refusal>,
) -> Response {
    let status = refusal.as_ref().map_or(StatusCode::OK, |r| r.status);
    let title = format!("Edit the key {}", key.label);
    let config = &ctx.listed.state.config;
    let lost = Grid::stored(&key.limits).is_none();
    let details_seen = seen::key(config, key, project_of(ctx, key));
    ctx.show(Current::Project(&key.project), status, &title, |view| {
        let action = format!("{}/keys/{}/edit", view.base, key.id);
        let back = format!("projects/{}", key.project);
        let failing = refusal.as_ref().and_then(|r| r.field.as_deref());
        html! {
            h1 { (title) }
            (alert(refusal.as_ref()))
            form class="stack" method="post" action=(action) {
                input type="hidden" name="token" value=(view.token);
                input type="hidden" name="part" value="details";
                input type="hidden" name=(seen::FIELD) value=(details_seen);
                (fields::name_field("label", "Label", &details.label, refusal.as_ref()))
                (project_field(view, &details.project))
                (fields::providers(config, &details.choice, &key.providers))
                (submit(view, "Save key", &back))
            }
            form class="stack" method="post" action=(action) {
                input type="hidden" name="token" value=(view.token);
                input type="hidden" name="part" value="limits";
                input type="hidden" name=(seen::FIELD) value=(seen::limits(&key.limits));
                p class="muted" { "Limits are saved separately from the fields above." }
                (fields::limits(grid, lost, failing))
                (submit(view, "Save limits", &back))
            }
        }
    })
    .await
}

/// A project that is not listed any more is never stood in for by another:
/// one has to be chosen.
fn project_field(view: &View, chosen: &str) -> Markup {
    let projects = &view.listed.projects;
    let listed = projects
        .iter()
        .any(|project| project.id.to_string() == chosen);
    html! {
        div class="field" {
            label for="project" { "Project" }
            select id="project" name="project" required {
                @if !listed {
                    option value="" selected { "Choose a project" }
                }
                @for project in &view.listed.projects {
                    option value=(project.id) selected[project.id.to_string() == chosen] {
                        (project.name)
                    }
                }
            }
        }
    }
}
