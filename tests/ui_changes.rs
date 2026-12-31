//! The forms of the web UI that change projects, keys and accounts.

#[path = "ui_changes/accounts.rs"]
mod accounts;
#[path = "ui_changes/changes.rs"]
mod changes;
mod common;
#[path = "ui_changes/expiry.rs"]
mod expiry;
#[path = "ui_changes/forms.rs"]
mod forms;
#[path = "ui_changes/held.rs"]
mod held;
#[path = "ui_changes/keys.rs"]
mod keys;
#[path = "ui_changes/operator.rs"]
mod operator;
#[path = "ui_changes/refused.rs"]
mod refused;
#[path = "ui_changes/said.rs"]
mod said;
#[path = "ui_changes/stale.rs"]
mod stale;
