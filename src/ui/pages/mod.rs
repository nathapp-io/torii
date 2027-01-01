//! The pages, as HTML. Text that is not written here goes through maud's
//! escaping.

pub(super) mod accounts;
mod attention;
mod chart;
mod figures;
pub(super) mod forms;
pub(super) mod health;
mod layout;
pub(super) mod project;
pub(super) mod projects;
mod refusals;
pub(super) mod requests;
mod sign_in;
mod stopped;
mod tables;
mod times;
mod totals;
pub(super) mod usage;

use axum::http::StatusCode;
use axum::response::Html;
use maud::html;

pub(super) use sign_in::{no_session, sign_in, signed_out, used_link};

/// A page that is not there, said to who is signed in at `base`.
pub(super) fn missing(base: &str) -> (StatusCode, Html<String>) {
    let body = html! {
        p { "There is no such page." }
        p { a class="button" href={ (base) "/" } { "All projects" } }
    };
    (StatusCode::NOT_FOUND, layout::card("Not found", body))
}

/// Why a request was not done.
pub(super) fn refused(status: StatusCode) -> (StatusCode, Html<String>) {
    let why = match status {
        StatusCode::BAD_REQUEST => "That form could not be read.",
        StatusCode::FORBIDDEN => "This request was not made from torii's own page.",
        StatusCode::METHOD_NOT_ALLOWED => "That method is not allowed.",
        StatusCode::CONFLICT => {
            "This form was already sent, or is too old. Nothing was changed by sending it again."
        }
        StatusCode::PAYLOAD_TOO_LARGE => "The request is too large.",
        StatusCode::REQUEST_TIMEOUT => "The request took too long to arrive. Nothing was changed.",
        _ => "Something went wrong.",
    };
    // Sent twice, the reply shown is the second one, not the one with the key.
    let lost = status == StatusCode::CONFLICT;
    let body = html! {
        p { (why) }
        @if lost {
            p {
                "If you were making or replacing a key and did not see it, "
                "replace that key again."
            }
        }
    };
    let page = layout::card("Not done", body);
    (status, page)
}
