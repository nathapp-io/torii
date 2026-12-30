//! Making, changing, stopping and removing a project.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use maud::html;

use super::fields::{self, Choice, Grid, value};
use super::keys::submit;
use super::project_questions::{deleting, disabling};
use super::seen;
use super::{Context, Named, Question, Refusal, Sent, UNCHANGED, alert, is_gone, named};
use crate::admin::{self, BY_UI, NewProject, ProjectEdit, ProjectInfo};
use crate::store::DEFAULT_PROJECT;
use crate::ui::App;
use crate::ui::pages::layout::Current;
use crate::ui::pages::tables::PROJECT_ID;
use crate::ui::signed_in::{Form, SignedIn};

/// What a project's form shows of its name and providers.
struct Details {
    name: String,
    choice: Choice,
}

impl Details {
    fn stored(ctx: &Context, project: &ProjectInfo) -> Details {
        Details {
            name: project.name.clone(),
            choice: Choice::stored(&ctx.listed.state.config, &project.providers),
        }
    }

    /// Only what differs from what is stored; `None` when nothing does.
    fn edit(&self, ctx: &Context, project: &ProjectInfo) -> Result<Option<ProjectEdit>, Refusal> {
        let stored = Details::stored(ctx, project);
        let mut edit = ProjectEdit {
            name: (self.name != project.name).then(|| self.name.clone()),
            providers: None,
            all_providers: false,
        };
        let lost = fields::unreadable(&ctx.listed.state.config, &project.providers);
        if lost || self.choice.differs(&stored.choice) || self.choice.contradicts(&stored.choice) {
            edit.providers = self.choice.wanted(&stored.choice)?;
            edit.all_providers = edit.providers.is_none();
        }
        let same = edit.name.is_none() && edit.providers.is_none() && !edit.all_providers;
        Ok((!same).then_some(edit))
    }
}

pub(super) async fn new_form(signed: SignedIn, State(app): State<App>) -> Response {
    let ctx = match Context::read(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let details = Details {
        name: String::new(),
        choice: Choice::every(),
    };
    new_page(&ctx, &details, &Grid::default(), None).await
}

pub(super) async fn create(
    signed: SignedIn,
    State(app): State<App>,
    Form(sent): Form<Sent>,
) -> Response {
    let ctx = match Context::change(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let details = Details {
        name: value(&sent, "name").trim().to_string(),
        choice: Choice::sent(&sent),
    };
    let grid = Grid::sent(&sent);
    let named = admin::check_project_name(&details.name).map_err(|error| Refusal::of(&error));
    let (providers, chosen) = fields::apart(details.choice.wanted(&Choice::every()));
    if let Err(refusal) = Refusal::all(vec![named, chosen, grid.check()]) {
        return new_page(&ctx, &details, &grid, Some(refusal)).await;
    }
    let new = NewProject {
        name: details.name.clone(),
        providers,
        limits: grid.texts(),
    };
    match admin::create_project(&ctx.listed.state, new, BY_UI).await {
        Ok(made) => {
            let mut notices = vec![format!("The project {} is created.", details.name)];
            notices.extend(made.warnings);
            ctx.led_to(&format!("projects/{}", details.name), notices)
        }
        Err(error) => new_page(&ctx, &details, &grid, Some(Refusal::of(&error))).await,
    }
}

async fn new_page(
    ctx: &Context,
    details: &Details,
    grid: &Grid,
    refusal: Option<Refusal>,
) -> Response {
    let status = refusal.as_ref().map_or(StatusCode::OK, |r| r.status);
    let config = &ctx.listed.state.config;
    ctx.show(Current::NewProject, status, "New project", |view| {
        html! {
            h1 { "New project" }
            (alert(refusal.as_ref()))
            form class="stack" method="post" action={ (view.base) "/new-project" } {
                input type="hidden" name="token" value=(view.token);
                (fields::name_field("name", "Name", &details.name, refusal.as_ref()))
                (fields::providers(config, &details.choice, &None))
                (fields::limits(grid, false, refusal.as_ref()))
                (submit(view, "Create project", ""))
            }
        }
    })
    .await
}

pub(super) async fn edit_form(signed: SignedIn, State(app): State<App>, path: Named) -> Response {
    let ctx = match Context::read(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let Some(project) = ctx.project(named(path).as_deref()) else {
        return ctx.gone("project").await;
    };
    stored_page(&ctx, project, None).await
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
    let project = match ctx.shown_project(named(path).as_deref(), &sent).await {
        Ok(project) => project,
        Err(refused) => return refused,
    };
    if value(&sent, seen::FIELD) != seen::project(&ctx.listed.state.config, project) {
        return stored_page(&ctx, project, Some(Refusal::stale())).await;
    }
    // The form of `default` has no name to send.
    let name = match sent.iter().any(|(found, _)| found == "name") {
        true => value(&sent, "name").trim().to_string(),
        false => project.name.clone(),
    };
    let choice = Choice::sent(&sent);
    save(&ctx, project, Details { name, choice }, &sent).await
}

/// The form is checked whole before anything of it is written: the limits are
/// a change of their own, and half of a form must not be saved for a typo.
async fn save(ctx: &Context, project: &ProjectInfo, details: Details, sent: &Sent) -> Response {
    let grid = Grid::sent(sent);
    let named = match details.name == project.name {
        true => Ok(()),
        false => admin::check_project_name(&details.name).map_err(|error| Refusal::of(&error)),
    };
    let (edit, chosen) = match details.edit(ctx, project) {
        Ok(edit) => (edit, Ok(())),
        Err(refusal) => (None, Err(refusal)),
    };
    let left = edit.is_some() && fields::untouched(&grid, &project.limits, sent);
    let removed = match left {
        true => Ok(()),
        false => fields::removal(&grid, &project.limits, sent),
    };
    if let Err(refusal) = Refusal::all(vec![named, chosen, grid.check(), removed]) {
        return edit_page(ctx, project, &details, &grid, Some(refusal)).await;
    }
    let limited = !left && !grid.same_as(&project.limits);
    let mut notices = vec![match edit.is_some() || limited {
        true => format!("The project {} is saved.", details.name),
        false => UNCHANGED.to_string(),
    }];
    if left {
        notices.push(fields::LEFT.to_string());
    }
    let state = &ctx.listed.state;
    let saved = edit.is_some();
    if let Some(edit) = edit
        && let Err(error) = admin::edit_project(state, &project.name, edit, BY_UI).await
    {
        if is_gone(&error, "project") {
            return ctx.gone("project").await;
        }
        return edit_page(ctx, project, &details, &grid, Some(Refusal::of(&error))).await;
    }
    let to = format!("projects/{}", details.name);
    if limited {
        // Last, since they go by the new name.
        match admin::set_project_limits(state, &details.name, &grid.texts(), BY_UI).await {
            Ok(warnings) => notices.extend(warnings),
            Err(error) if is_gone(&error, "project") => return ctx.gone("project").await,
            // The form of the old name would lead nowhere.
            Err(error) if saved => {
                let said = format!(
                    "The project {} is saved, but torii could not finish its limits. \
                     Check them before you try again.",
                    details.name
                );
                let refusal = Refusal::new(error.status(), &said, None);
                return ctx.not_done(refusal, &to).await;
            }
            Err(error) => {
                let refusal = Some(Refusal::of(&error));
                return edit_page(ctx, project, &details, &grid, refusal).await;
            }
        }
    }
    ctx.led_to(&to, notices)
}

/// The form as what it changes is stored.
async fn stored_page(ctx: &Context, project: &ProjectInfo, refusal: Option<Refusal>) -> Response {
    let details = Details::stored(ctx, project);
    let grid = Grid::stored(&project.limits).unwrap_or_default();
    edit_page(ctx, project, &details, &grid, refusal).await
}

/// The form says what is stored as it shows it, also after a refusal: what was
/// typed is then still a change of that.
async fn edit_page(
    ctx: &Context,
    project: &ProjectInfo,
    details: &Details,
    grid: &Grid,
    refusal: Option<Refusal>,
) -> Response {
    let status = refusal.as_ref().map_or(StatusCode::OK, |r| r.status);
    let title = format!("Edit the project {}", project.name);
    let config = &ctx.listed.state.config;
    let lost = Grid::stored(&project.limits).is_none();
    ctx.show(Current::Project(&project.name), status, &title, |view| {
        let action = format!("{}/projects/{}/edit", view.base, project.name);
        let back = format!("projects/{}", project.name);
        html! {
            h1 { (title) }
            (alert(refusal.as_ref()))
            form class="stack" method="post" action=(action) {
                input type="hidden" name="token" value=(view.token);
                input type="hidden" name=(PROJECT_ID) value=(project.id);
                input type="hidden" name=(seen::FIELD) value=(seen::project(config, project));
                @if project.name == DEFAULT_PROJECT {
                    p class="muted" { "The project default cannot be renamed." }
                } @else {
                    (fields::name_field("name", "Name", &details.name, refusal.as_ref()))
                }
                (fields::providers(config, &details.choice, &project.providers))
                p class="muted" { "These limits are shared by all keys of the project." }
                (fields::limits(grid, lost, refusal.as_ref()))
                (submit(view, "Save project", &back))
            }
        }
    })
    .await
}

async fn question(
    ctx: &Context,
    project: &ProjectInfo,
    question: Question<'_>,
    refusal: Option<Refusal>,
) -> Response {
    let current = Current::Project(&project.name);
    ctx.ask(current, question, refusal).await
}

async fn asked(
    signed: SignedIn,
    app: App,
    path: Named,
    about: fn(&ProjectInfo) -> Question<'static>,
) -> Response {
    let ctx = match Context::read(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    match ctx.project(named(path).as_deref()) {
        Some(project) => question(&ctx, project, about(project), None).await,
        None => ctx.gone("project").await,
    }
}

pub(super) async fn ask_disable(s: SignedIn, State(app): State<App>, path: Named) -> Response {
    asked(s, app, path, disabling).await
}

pub(super) async fn ask_delete(s: SignedIn, State(app): State<App>, path: Named) -> Response {
    asked(s, app, path, deleting).await
}

async fn set_enabled(
    signed: SignedIn,
    app: App,
    path: Named,
    sent: Sent,
    enabled: bool,
) -> Response {
    let ctx = match Context::change(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let project = match ctx.shown_project(named(path).as_deref(), &sent).await {
        Ok(project) => project,
        Err(refused) => return refused,
    };
    let state = &ctx.listed.state;
    let back = format!("projects/{}", project.name);
    match admin::set_project_enabled(state, &project.name, enabled, BY_UI).await {
        Ok(()) => {
            let what = if enabled { "enabled" } else { "disabled" };
            ctx.led_to(
                &back,
                vec![format!("The project {} is {what}.", project.name)],
            )
        }
        Err(error) if is_gone(&error, "project") => ctx.gone("project").await,
        Err(error) => ctx.not_done(Refusal::of(&error), &back).await,
    }
}

pub(super) async fn enable(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(sent): Form<Sent>,
) -> Response {
    set_enabled(s, app, path, sent, true).await
}

pub(super) async fn disable(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(sent): Form<Sent>,
) -> Response {
    set_enabled(s, app, path, sent, false).await
}

pub(super) async fn delete(
    signed: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(sent): Form<Sent>,
) -> Response {
    let ctx = match Context::change(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let project = match ctx.shown_project(named(path).as_deref(), &sent).await {
        Ok(project) => project,
        Err(refused) => return refused,
    };
    match admin::delete_project(&ctx.listed.state, &project.name, BY_UI).await {
        Ok(()) => ctx.led_to(
            "",
            vec![format!("The project {} is deleted.", project.name)],
        ),
        Err(error) if is_gone(&error, "project") => ctx.gone("project").await,
        Err(error) => {
            let refusal = Some(Refusal::of(&error));
            question(&ctx, project, deleting(project), refusal).await
        }
    }
}
