//! The figures above the projects: what all of them did, and whether there are
//! accounts to do it with.

use maud::{Html as Markup, html};

use super::figures::{count, sum};
use super::layout::View;
use super::refusals::Refusals;
use crate::admin::AccountInfo;
use crate::limits::Window;
use crate::ui::numbers::Numbers;

pub(super) fn totals(
    view: &View,
    month: &Numbers,
    refused: &Refusals,
    accounts: Option<&[AccountInfo]>,
) -> Markup {
    let today = view.numbers.total(Window::Day);
    let month = month.total(Window::Month);
    let requests = today
        .as_ref()
        .map_or("-".to_string(), |total| count(total.requests as f64));
    // One of a provider that is gone from the config is not asked.
    let configured = &view.listed.state.config.providers;
    let accounts = accounts.map(|accounts| {
        let asked = accounts
            .iter()
            .filter(|account| configured.contains_key(&account.provider));
        let asked: Vec<_> = asked.collect();
        let ready = asked.iter().filter(|account| account.state == "active");
        match asked.len() {
            0 => "0".to_string(),
            all => format!("{} of {all}", ready.count()),
        }
    });
    html! {
        dl class="totals" {
            div { dt { "Requests today" } " " dd { (requests) } }
            div { dt { "Refused today" } " " dd { (refused.today()) } }
            div {
                dt { "Cost today" } " "
                dd {
                    (sum(today.as_ref())) " "
                    span class="beside muted" { "this month " (sum(month.as_ref())) }
                }
            }
            div { dt { "Accounts ready" } " " dd { (accounts.as_deref().unwrap_or("-")) } }
        }
    }
}
