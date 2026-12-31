//! Changing a key: its label, project and providers, and its own limits.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use maud::{Html as Markup, html};

use super::fields::{self, Choice, Grid, value};
use super::keys::submit;
use super::seen;
use super::{Context, Named, Refusal, Sent, UNCHANGED, alert, is_gone, named};
use crate::admin::{self, ApiError, BY_UI, KeyEdit, KeyInfo};
use crate::ui::App;
use crate::ui::pages::figures::{stamp, time};
use crate::ui::pages::layout::{Current, View};
use crate::ui::signed_in::{Form, SignedIn};

/// What the form of a key's page shows beside its limits.
struct Details {
    label: String,
    /// The id of the chosen project, as written: its name may go to another.
    project: String,
    /// The date of the expiry, or empty.
    expires: String,
    choice: Choice,
}

impl Details {
    fn stored(ctx: &Context, key: &KeyInfo) -> Details {
        Details {
            label: key.label.clone(),
            project: project_of(ctx, key).map_or_else(String::new, |id| id.to_string()),
            expires: date_of(key),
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
            // Empty is an answer here, unlike for the others.
            expires: match sent.iter().any(|(found, _)| found == "expires") {
                true => value(sent, "expires").trim().to_string(),
                false => stored.expires,
            },
            choice: Choice::sent(sent),
        }
    }

    /// Only what differs from what is stored, so that the rest is not checked
    /// or written again. `None` when nothing does.
    fn edit(&self, ctx: &Context, key: &KeyInfo) -> Result<Option<KeyEdit>, Refusal> {
        let stored = Details::stored(ctx, key);
        let moved = self.project != stored.project;
        let (project, found) = match moved.then(|| self.chosen(ctx)).transpose() {
            Ok(project) => (project, Ok(())),
            Err(refusal) => (None, Err(refusal)),
        };
        let redated = self.expires != stored.expires;
        let mut edit = KeyEdit {
            label: (self.label != key.label).then(|| self.label.clone()),
            project,
            providers: None,
            all_providers: false,
            // A stored time of day is kept when the date stays.
            expires: Some(self.expires.clone()).filter(|date| redated && !date.is_empty()),
            no_expiry: redated && self.expires.is_empty(),
        };
        let lost = fields::unreadable(&ctx.listed.state.config, &key.providers);
        let mut chosen = Ok(());
        if lost || self.choice.differs(&stored.choice) || self.choice.contradicts(&stored.choice) {
            (edit.providers, chosen) = fields::apart(self.choice.wanted(&stored.choice));
            edit.all_providers = edit.providers.is_none();
        }
        Refusal::all(vec![found, chosen])?;
        let same = edit.label.is_none()
            && edit.project.is_none()
            && edit.providers.is_none()
            && !edit.all_providers
            && !redated;
        Ok((!same).then_some(edit))
    }

    /// The name of the chosen project, which the change goes by.
    fn chosen(&self, ctx: &Context) -> Result<String, Refusal> {
        let mut projects = ctx.listed.projects.iter();
        let found = projects.find(|project| project.id.to_string() == self.project);
        found.map(|project| project.name.clone()).ok_or_else(|| {
            let message = "No such project";
            Refusal::new(StatusCode::NOT_FOUND, message, Some("project"))
        })
    }
}

/// The day of its expiry in UTC, as a date field takes it.
fn date_of(key: &KeyInfo) -> String {
    let at = key.expires_at.as_deref().unwrap_or_default();
    at.get(..10).unwrap_or_default().to_string()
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
    let stored = seen::key(&ctx.listed.state.config, key, project_of(&ctx, key));
    if value(&sent, seen::FIELD) != stored {
        return stored_page(&ctx, key, Some(Refusal::stale())).await;
    }
    save(&ctx, key, Details::sent(&ctx, &sent, key), &sent).await
}

/// The form is checked whole before anything of it is written: the limits are
/// a change of their own, and half of a form must not be saved for a typo.
async fn save(ctx: &Context, key: &KeyInfo, details: Details, sent: &Sent) -> Response {
    let grid = Grid::sent(sent);
    let labelled = match details.label == key.label {
        true => Ok(()),
        false => admin::check_name("label", &details.label).map_err(|error| Refusal::of(&error)),
    };
    let (edit, chosen) = match details.edit(ctx, key) {
        Ok(edit) => (edit, Ok(())),
        Err(refusal) => (None, Err(refusal)),
    };
    let left = edit.is_some() && fields::untouched(&grid, &key.limits, sent);
    let removed = match left {
        true => Ok(()),
        false => fields::removal(&grid, &key.limits, sent),
    };
    if let Err(refusal) = Refusal::all(vec![labelled, chosen, grid.check(), removed]) {
        return edit_page(ctx, key, &details, &grid, Some(refusal)).await;
    }
    let limited = !left && !grid.same_as(&key.limits);
    let mut notices = vec![match edit.is_some() || limited {
        true => format!("The key {} is saved.", details.label),
        false => UNCHANGED.to_string(),
    }];
    if left {
        notices.push(fields::LEFT.to_string());
    }
    let moved = edit.as_ref().and_then(|edit| edit.project.clone());
    let project = moved.unwrap_or_else(|| key.project.clone());
    match write(ctx, key, edit, limited.then_some(&grid)).await {
        Ok(warnings) => {
            notices.extend(warnings);
            ctx.led_to(&format!("projects/{project}"), notices)
        }
        Err(error) if is_gone(&error, "key") => ctx.gone("key").await,
        Err(error) => edit_page(ctx, key, &details, &grid, Some(Refusal::of(&error))).await,
    }
}

/// What differs, the limits last: what they warn of depends on the project.
/// Returns the warnings.
async fn write(
    ctx: &Context,
    key: &KeyInfo,
    edit: Option<KeyEdit>,
    limits: Option<&Grid>,
) -> Result<Vec<String>, ApiError> {
    let state = &ctx.listed.state;
    if let Some(edit) = edit {
        admin::edit_key(state, key.id, edit, BY_UI).await?;
    }
    match limits {
        Some(grid) => admin::set_key_limits(state, key.id, &grid.texts(), BY_UI).await,
        None => Ok(Vec::new()),
    }
}

/// The form as what it changes is stored.
async fn stored_page(ctx: &Context, key: &KeyInfo, refusal: Option<Refusal>) -> Response {
    let details = Details::stored(ctx, key);
    let grid = Grid::stored(&key.limits).unwrap_or_default();
    edit_page(ctx, key, &details, &grid, refusal).await
}

/// The form says what is stored as it shows it, also after a refusal: what was
/// typed is then still a change of that.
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
    let stored = seen::key(config, key, project_of(ctx, key));
    ctx.show(Current::Project(&key.project), status, &title, |view| {
        let action = format!("{}/keys/{}/edit", view.base, key.id);
        let now = stamp(view.listed.state.clock.now());
        // Not known of a key from before torii kept it.
        let made = key.created_at.as_deref();
        let made = made.map_or("-".to_string(), |at| time(at, &now));
        let back = format!("projects/{}", key.project);
        html! {
            h1 { (title) }
            (alert(refusal.as_ref()))
            p class="muted" data-utc=[&key.created_at] { "Made: " (made) }
            form class="stack" method="post" action=(action) {
                input type="hidden" name="token" value=(view.token);
                input type="hidden" name=(seen::FIELD) value=(stored);
                (fields::name_field("label", "Label", &details.label, refusal.as_ref()))
                (project_field(view, &details.project))
                (fields::expiry(&details.expires, refusal.as_ref()))
                (fields::providers(config, &details.choice, &key.providers))
                (fields::limits(grid, lost, refusal.as_ref()))
                (submit(view, "Save key", &back))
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
