//! Signing in and out, and what is said to one who is not signed in.

use axum::http::StatusCode;
use axum::response::Html;
use maud::html;

use super::layout::card;

pub(in crate::ui) fn sign_in(code: &str) -> Html<String> {
    let body = html! {
        p {
            "The link from " code { "torii ui" } " works once, within 2 minutes. "
            "You stay signed in for up to 12 hours, or until 1 hour without use."
        }
        form method="post" action="/login" {
            input type="hidden" name="code" value=(code);
            button type="submit" { "Sign in" }
        }
    };
    card("Sign in to this gateway", body)
}

pub(in crate::ui) fn used_link() -> (StatusCode, Html<String>) {
    let body = html! {
        p {
            "This link has been used or is too old. "
            "Run " code { "torii ui" } " for a new one."
        }
    };
    (StatusCode::UNAUTHORIZED, card("Not signed in", body))
}

pub(in crate::ui) fn no_session() -> (StatusCode, Html<String>) {
    let body = html! {
        p { "Run " code { "torii ui" } " to get a sign-in link" }
    };
    (StatusCode::UNAUTHORIZED, card("Not signed in", body))
}

pub(in crate::ui) fn signed_out() -> Html<String> {
    let body = html! {
        p { "Run " code { "torii ui" } " to sign in again." }
    };
    card("Signed out", body)
}
