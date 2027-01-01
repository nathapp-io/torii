//! The PostgreSQL backend. Like the SQLite one it is given plain values and
//! returns plain rows. No error it gives shows the server's address.

mod accounts;
mod attempts;
mod check;
mod errors;
mod keys;
mod ledger;
mod parallel;
mod pool;
mod projects;
mod prune;
mod refreshes;
mod refusals;
mod requests;
mod reset;
mod rotate;
mod schema;
mod sessions;
mod target;
#[cfg(test)]
mod tests;
mod uncounted;
mod why;

pub(super) use errors::{is_about_the_row, shown, trouble};
#[cfg(test)]
pub(super) use ledger::TOTALS;
pub(super) use pool::Postgres;
use pool::begin;
#[cfg(test)]
pub(crate) use pool::{CALL_TIME, REPORT_TIME};
#[cfg(test)]
pub(super) use schema::MIGRATIONS;
pub use target::{PgTarget, TargetError};
#[cfg(test)]
pub(super) use uncounted::UNCOUNTED;
