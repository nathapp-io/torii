//! The forms and questions that change things, and what they share: who is
//! asked for, where a change leads, and how one that was not done is said.

mod accounts;
mod fields;
mod key_edit;
mod keys;
mod project_questions;
mod projects;
mod seen;

use axum::Router;
use axum::extract::Path;
use axum::extract::rejection::PathRejection;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use maud::{Html as Markup, html};

use self::fields::value;
use super::layout::{Current, Listed, View, card, page};
use super::tables::PROJECT_ID;
use crate::admin::{ApiError, KeyInfo, ProjectInfo};
use crate::ui::App;
use crate::ui::numbers::Numbers;
use crate::ui::signed_in::SignedIn;

/// Said when a change may or may not have been made.
const UNFINISHED: &str = "torii could not finish this. Check the page before you try again.";

/// Said when an edit form no longer shows what is stored.
const STALE: &str = "This was changed in the meantime. Nothing was changed. Here is how it is now:";

/// Said when what was asked for is so already.
const UNCHANGED: &str = "Nothing was changed.";

/// Said when a project's name has gone to another since the page was shown.
const CHANGED: &str = "This project was changed in the meantime. Nothing was changed.";

pub(in crate::ui) fn routes() -> Router<App> {
    Router::new()
        .route(
            "/s/{path}/new-project",
            get(projects::new_form).post(projects::create),
        )
        .route(
            "/s/{path}/projects/{name}/edit",
            get(projects::edit_form).post(projects::edit),
        )
        .route(
            "/s/{path}/projects/{name}/disable",
            get(projects::ask_disable).post(projects::disable),
        )
        .route(
            "/s/{path}/projects/{name}/delete",
            get(projects::ask_delete).post(projects::delete),
        )
        .route("/s/{path}/projects/{name}/enable", post(projects::enable))
        .route(
            "/s/{path}/projects/{name}/new-key",
            get(keys::new_form).post(keys::create),
        )
        .route(
            "/s/{path}/keys/{id}/edit",
            get(key_edit::edit_form).post(key_edit::edit),
        )
        .route(
            "/s/{path}/keys/{id}/replace",
            get(keys::ask_replace).post(keys::replace),
        )
        .route(
            "/s/{path}/keys/{id}/disable",
            get(keys::ask_disable).post(keys::disable),
        )
        .route(
            "/s/{path}/keys/{id}/delete",
            get(keys::ask_delete).post(keys::delete),
        )
        .route("/s/{path}/keys/{id}/enable", post(keys::enable))
        .route(
            "/s/{path}/accounts/{id}/disable",
            get(accounts::ask_disable).post(accounts::disable),
        )
        .route(
            "/s/{path}/accounts/{id}/delete",
            get(accounts::ask_delete).post(accounts::delete),
        )
        .route("/s/{path}/accounts/{id}/enable", post(accounts::enable))
        .route("/s/{path}/accounts/{id}/up", post(accounts::up))
        .route("/s/{path}/accounts/{id}/down", post(accounts::down))
}

/// The fields of a form as they were sent, ticked boxes and all.
type Sent = Vec<(String, String)>;

/// The name or id of a route, when the path holds one that can be read.
type Named = Result<Path<(String, String)>, PathRejection>;

fn named(path: Named) -> Option<String> {
    path.ok().map(|Path((_, name))| name)
}

/// An id as torii writes it: digits, and none of the other ways to write one.
fn id(text: &str) -> Option<i64> {
    let written = text.bytes().all(|byte| byte.is_ascii_digit()) && !text.starts_with('0');
    text.parse().ok().filter(|_| written)
}

/// Why a change was not made, as the page says it.
struct Refusal {
    status: StatusCode,
    /// Each with the id of the field it is about.
    reasons: Vec<(String, Option<String>)>,
}

impl Refusal {
    fn new(status: StatusCode, message: &str, field: Option<&str>) -> Refusal {
        Refusal {
            status,
            reasons: vec![(message.to_string(), field.map(String::from))],
        }
    }

    /// Said above the form as it is now.
    fn stale() -> Refusal {
        Refusal::new(StatusCode::CONFLICT, STALE, None)
    }

    fn invalid(field: &str, message: &str) -> Refusal {
        Refusal::new(StatusCode::BAD_REQUEST, message, Some(field))
    }

    /// The function's own words, but not where they cannot say whether the
    /// change was made.
    fn of(error: &ApiError) -> Refusal {
        let status = error.status();
        match status.is_server_error() {
            true => Refusal::new(status, UNFINISHED, None),
            false => Refusal::new(status, &said(error.message()), field_of(error.message())),
        }
    }

    /// All of `checks` that failed as one, so that a form is mended in one go.
    /// Each is of the form alone, before anything is changed.
    fn all(checks: Vec<Result<(), Refusal>>) -> Result<(), Refusal> {
        let failed = checks.into_iter().filter_map(Result::err);
        let together = failed.reduce(|mut one, other| {
            one.reasons.extend(other.reasons);
            one
        });
        together.map_or(Ok(()), Err)
    }

    fn is_about(&self, id: &str) -> bool {
        let mut fields = self.reasons.iter().map(|(_, field)| field.as_deref());
        fields.any(|field| field == Some(id))
    }
}

/// Whether the page marks the field as wrong.
fn wrong(refusal: Option<&Refusal>, id: &str) -> bool {
    refusal.is_some_and(|refusal| refusal.is_about(id))
}

/// The API's words as a sentence starts, without its marks around a field.
fn said(message: &str) -> String {
    let plain = message.replace('`', "");
    let mut rest = plain.chars();
    rest.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(rest).collect()
    })
}

fn field_of(message: &str) -> Option<&'static str> {
    let starts = |words: &str| message.starts_with(words);
    match message {
        _ if starts("`label`") || starts("a key with that label") => Some("label"),
        _ if starts("`name`") || starts("a project with that name") => Some("name"),
        _ if starts("`providers`") || starts("provider `") => Some("providers"),
        _ if starts("`expires`") => Some("expires"),
        "no such project" => Some("project"),
        _ => None,
    }
}

/// Whether the function found what the page is about gone.
fn is_gone(error: &ApiError, what: &str) -> bool {
    error.message() == format!("no such {what}")
}

/// At the top of the page, and read out when it opens.
fn alert(refusal: Option<&Refusal>) -> Markup {
    html! {
        @if let Some(refusal) = refusal {
            div id="error" class="alert" role="alert" tabindex="-1" autofocus {
                @for (message, field) in &refusal.reasons {
                    @if let Some(field) = field {
                        p { a href={ "#" (field) } { (message) } }
                    } @else {
                        p { (message) }
                    }
                }
            }
        }
    }
}

/// A question asked before something is stopped or removed.
struct Question<'a> {
    title: String,
    lines: Vec<String>,
    /// The button that does it, when it can be done.
    button: Option<&'a str>,
    /// The project it is asked about, when it is about one.
    project: Option<i64>,
    /// Where the form goes, and where Cancel leads, after the session's path.
    action: String,
    back: String,
}

/// A signed-in request: who asks, and the lists as they are now.
struct Context {
    app: App,
    signed: SignedIn,
    listed: Listed,
}

impl Context {
    async fn read(signed: SignedIn, app: App) -> Result<Context, Response> {
        let listed = Listed::read(&app).await?;
        Ok(Context {
            app,
            signed,
            listed,
        })
    }

    /// `read` for a form that was sent, whose token is used up: it says that
    /// nothing is known to have been done.
    async fn change(signed: SignedIn, app: App) -> Result<Context, Response> {
        let read = Context::read(signed, app).await;
        read.map_err(|failed| {
            let body = html! { p { (UNFINISHED) } };
            (failed.status(), card("Not done", body)).into_response()
        })
    }

    async fn show(
        &self,
        current: Current<'_>,
        status: StatusCode,
        title: &str,
        body: impl FnOnce(&View) -> Markup,
    ) -> Response {
        let numbers = self.listed.numbers(&self.app).await;
        self.render(&numbers, current, status, title, body)
    }

    /// `show` with numbers that the caller has.
    fn render(
        &self,
        numbers: &Numbers,
        current: Current<'_>,
        status: StatusCode,
        title: &str,
        body: impl FnOnce(&View) -> Markup,
    ) -> Response {
        let view = View::new(&self.signed, &self.listed, numbers, current);
        let body = body(&view);
        (status, page(&view, title, body)).into_response()
    }

    /// To `to`, which is relative to the session's path, and `notices` there.
    fn led_to(&self, to: &str, notices: Vec<String>) -> Response {
        self.signed.sessions.notice(&self.signed.session, notices);
        let location = format!("{}/{to}", self.signed.base);
        (StatusCode::SEE_OTHER, [(LOCATION, location)]).into_response()
    }

    async fn gone(&self, what: &str) -> Response {
        let status = StatusCode::NOT_FOUND;
        self.show(Current::Nothing, status, "Not found", |_| {
            html! {
                h1 { "Not found" }
                p { "This " (what) " no longer exists." }
            }
        })
        .await
    }

    /// A change with no form to show again, and why it was not made.
    async fn not_done(&self, refusal: Refusal, back: &str) -> Response {
        self.show(Current::Nothing, refusal.status, "Not done", |view| {
            html! {
                h1 { "Not done" }
                (alert(Some(&refusal)))
                p { a href={ (view.base) "/" (back) } { "Back" } }
            }
        })
        .await
    }

    async fn ask(
        &self,
        current: Current<'_>,
        question: Question<'_>,
        refusal: Option<Refusal>,
    ) -> Response {
        let status = refusal.as_ref().map_or(StatusCode::OK, |r| r.status);
        self.show(current, status, &question.title, |view| {
            html! {
                h1 { (question.title) }
                (alert(refusal.as_ref()))
                @for line in &question.lines {
                    p { (line) }
                }
                form method="post" action={ (view.base) "/" (question.action) } {
                    input type="hidden" name="token" value=(view.token);
                    @if let Some(id) = question.project {
                        input type="hidden" name=(PROJECT_ID) value=(id);
                    }
                    div class="actions" {
                        @if let Some(words) = question.button {
                            button type="submit" class="danger" { (words) }
                        }
                        a class="button plain" href={ (view.base) "/" (question.back) } {
                            "Cancel"
                        }
                    }
                }
            }
        })
        .await
    }

    fn project(&self, name: Option<&str>) -> Option<&ProjectInfo> {
        let mut projects = self.listed.projects.iter();
        projects.find(|project| Some(project.name.as_str()) == name)
    }

    /// The project that a form sent for `name` was made for: the name may
    /// have gone to another since, which is then left alone. What follows goes
    /// by the name again, so nothing slow may come between.
    async fn shown_project(
        &self,
        name: Option<&str>,
        sent: &Sent,
    ) -> Result<&ProjectInfo, Response> {
        let Some(project) = self.project(name) else {
            return Err(self.gone("project").await);
        };
        if value(sent, PROJECT_ID) != project.id.to_string() {
            let refusal = Refusal::new(StatusCode::CONFLICT, CHANGED, None);
            let back = format!("projects/{}", project.name);
            return Err(self.not_done(refusal, &back).await);
        }
        Ok(project)
    }

    fn key(&self, written: Option<&str>) -> Option<&KeyInfo> {
        let id = written.and_then(id)?;
        self.listed.keys.iter().find(|key| key.id == id)
    }
}
