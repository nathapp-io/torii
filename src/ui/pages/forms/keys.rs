//! Making, replacing, stopping and removing a gateway key.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use maud::{Html as Markup, html};

use super::fields::{self, Choice, Grid, value};
use super::{Context, Named, Question, Refusal, Sent, alert, is_gone, named};
use crate::admin::{self, BY_UI, CreatedKey, KeyInfo, NewKey, ProjectInfo};
use crate::ui::App;
use crate::ui::pages::layout::{Current, View};
use crate::ui::pages::tables::PROJECT_ID;
use crate::ui::signed_in::{Form, SignedIn};

/// What the form for a new key shows.
struct NewDraft {
    label: String,
    /// A date, or empty.
    expires: String,
    choice: Choice,
    grid: Grid,
}

pub(super) async fn new_form(signed: SignedIn, State(app): State<App>, path: Named) -> Response {
    let ctx = match Context::read(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let Some(project) = ctx.project(named(path).as_deref()) else {
        return ctx.gone("project").await;
    };
    let draft = NewDraft {
        label: String::new(),
        expires: String::new(),
        choice: Choice::every(),
        grid: Grid::default(),
    };
    new_page(&ctx, project, &draft, None).await
}

pub(super) async fn create(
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
    let draft = NewDraft {
        label: value(&sent, "label").trim().to_string(),
        expires: value(&sent, "expires").trim().to_string(),
        choice: Choice::sent(&sent),
        grid: Grid::sent(&sent),
    };
    let wanted = draft.choice.wanted(&Choice::every());
    let named = admin::check_name("label", &draft.label).map_err(|error| Refusal::of(&error));
    let (providers, chosen) = fields::apart(wanted);
    if let Err(refusal) = Refusal::all(vec![named, chosen, draft.grid.check()]) {
        return new_page(&ctx, project, &draft, Some(refusal)).await;
    }
    let new = NewKey {
        label: draft.label.clone(),
        providers,
        limits: draft.grid.texts(),
        project: Some(project.name.clone()),
        expires: Some(draft.expires.clone()).filter(|date| !date.is_empty()),
    };
    match admin::create_key(&ctx.listed.state, new, Some(project.id), BY_UI).await {
        Ok(made) => shown(&ctx, &draft.label, &project.name, made, false),
        Err(error) if is_gone(&error, "project") => ctx.gone("project").await,
        Err(error) => new_page(&ctx, project, &draft, Some(Refusal::of(&error))).await,
    }
}

async fn new_page(
    ctx: &Context,
    project: &ProjectInfo,
    draft: &NewDraft,
    refusal: Option<Refusal>,
) -> Response {
    let status = refusal.as_ref().map_or(StatusCode::OK, |r| r.status);
    let title = format!("New key in {}", project.name);
    let config = &ctx.listed.state.config;
    ctx.show(Current::Project(&project.name), status, &title, |view| {
        html! {
            h1 { (title) }
            (alert(refusal.as_ref()))
            form class="stack" method="post"
                action={ (view.base) "/projects/" (project.name) "/new-key" } {
                input type="hidden" name="token" value=(view.token);
                input type="hidden" name=(PROJECT_ID) value=(project.id);
                (fields::name_field("label", "Label", &draft.label, refusal.as_ref()))
                (fields::expiry(&draft.expires, refusal.as_ref()))
                (allowed(project))
                (fields::providers(config, &draft.choice, &None))
                (fields::limits(&draft.grid, false, refusal.as_ref()))
                (submit(view, "Create key", &format!("projects/{}", project.name)))
            }
        }
    })
    .await
}

/// What the project allows, since its keys can have no more.
fn allowed(project: &ProjectInfo) -> Markup {
    html! {
        @if let Some(list) = &project.providers {
            p class="muted" {
                "The project " (project.name) " allows: "
                @if list.is_empty() { "none" } @else { (list.join(", ")) }
                "."
            }
        }
    }
}

/// The button of a form, and the way out of it.
pub(super) fn submit(view: &View, words: &str, back: &str) -> Markup {
    html! {
        div class="actions" {
            button type="submit" { (words) }
            a class="button plain" href={ (view.base) "/" (back) } { "Cancel" }
        }
    }
}

/// The one reply that holds a key. It is not kept anywhere, so nothing may
/// stand between the change and this page: not even the numbers beside it are
/// waited for.
fn shown(ctx: &Context, label: &str, project: &str, made: CreatedKey, replaced: bool) -> Response {
    let title = "Store this key now";
    let numbers = ctx.listed.numbers_at_hand(&ctx.app);
    let current = Current::Project(project);
    ctx.render(&numbers, current, StatusCode::OK, title, |view| {
        html! {
            h1 { (title) }
            p { "torii cannot show it again." }
            @if replaced {
                p { "The old key no longer works." }
            }
            @for warning in &made.warnings {
                p class="notice" { (warning) }
            }
            div class="secret" {
                label for="key" { "New key" }
                textarea id="key" readonly rows="2" spellcheck="false" { (made.key) }
                div class="actions" {
                    button type="button" id="copy" hidden { "Copy" }
                    span id="copied" role="status" {}
                }
            }
            p class="muted" { "Key " (label) " in project " (project) }
            div class="actions" {
                a id="stored" href={ (view.base) "/projects/" (project) } class="button plain" {
                    "I have stored it"
                }
            }
        }
    })
}

/// The three things that are asked about first.
#[derive(Clone, Copy)]
enum Act {
    Replace,
    Disable,
    Delete,
}

impl Act {
    /// The route's word, the question, what happens, and the button.
    fn words(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Act::Replace => (
                "replace",
                "Replace",
                "The old key stops working at once.",
                "Replace the key",
            ),
            Act::Disable => (
                "disable",
                "Disable",
                "Requests with this key will be refused.",
                "Disable the key",
            ),
            Act::Delete => (
                "delete",
                "Delete",
                "This cannot be undone. Its usage stays in the reports.",
                "Delete the key",
            ),
        }
    }
}

async fn ask(ctx: &Context, key: &KeyInfo, act: Act) -> Response {
    let (route, verb, happens, button) = act.words();
    let question = Question {
        title: format!("{verb} the key {}?", key.label),
        lines: vec![
            format!("It is in the project {}.", key.project),
            happens.to_string(),
        ],
        button: Some(button),
        project: None,
        action: format!("keys/{}/{route}", key.id),
        back: format!("projects/{}", key.project),
    };
    let current = Current::Project(&key.project);
    ctx.ask(current, question, None).await
}

async fn asked(signed: SignedIn, app: App, path: Named, act: Act) -> Response {
    let ctx = match Context::read(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    match ctx.key(named(path).as_deref()) {
        Some(key) => ask(&ctx, key, act).await,
        None => ctx.gone("key").await,
    }
}

pub(super) async fn ask_replace(s: SignedIn, State(app): State<App>, path: Named) -> Response {
    asked(s, app, path, Act::Replace).await
}

pub(super) async fn ask_disable(s: SignedIn, State(app): State<App>, path: Named) -> Response {
    asked(s, app, path, Act::Disable).await
}

pub(super) async fn ask_delete(s: SignedIn, State(app): State<App>, path: Named) -> Response {
    asked(s, app, path, Act::Delete).await
}

/// What a button or an answered question does to a key.
enum Change {
    Replace,
    Enable(bool),
    Delete,
}

async fn change(signed: SignedIn, app: App, path: Named, change: Change) -> Response {
    let ctx = match Context::change(signed, app).await {
        Ok(ctx) => ctx,
        Err(failed) => return failed,
    };
    let Some(key) = ctx.key(named(path).as_deref()) else {
        return ctx.gone("key").await;
    };
    let state = &ctx.listed.state;
    let back = format!("projects/{}", key.project);
    let what = match change {
        Change::Enable(true) => "enabled",
        Change::Enable(false) => "disabled",
        Change::Replace => "replaced",
        Change::Delete => "deleted",
    };
    let done = match change {
        Change::Replace => match admin::replace_key(state, key.id, BY_UI).await {
            Ok(made) => return shown(&ctx, &key.label, &key.project, made, true),
            Err(error) => Err(error),
        },
        Change::Enable(enabled) => admin::set_key_enabled(state, key.id, enabled, BY_UI).await,
        Change::Delete => admin::delete_key(state, key.id, BY_UI)
            .await
            .map(|()| Vec::new()),
    };
    match done {
        Ok(warnings) => {
            let mut notices = vec![format!("The key {} is {what}.", key.label)];
            notices.extend(warnings);
            ctx.led_to(&back, notices)
        }
        Err(error) if is_gone(&error, "key") => ctx.gone("key").await,
        Err(error) => ctx.not_done(Refusal::of(&error), &back).await,
    }
}

pub(super) async fn replace(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    change(s, app, path, Change::Replace).await
}

pub(super) async fn enable(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    change(s, app, path, Change::Enable(true)).await
}

pub(super) async fn disable(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    change(s, app, path, Change::Enable(false)).await
}

pub(super) async fn delete(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    change(s, app, path, Change::Delete).await
}
