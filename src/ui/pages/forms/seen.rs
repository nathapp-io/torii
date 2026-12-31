//! What an edit form showed of what is stored. It writes back what it holds,
//! so one that no longer shows what is stored is not saved: that would undo a
//! change made in the meantime.

use std::collections::BTreeSet;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::fields;
use crate::admin::{KeyInfo, ProjectInfo};
use crate::config::Config;

/// The hidden field that carries it.
pub(super) const FIELD: &str = "seen";

/// Of the fields of a project's form.
pub(super) fn project(config: &Config, project: &ProjectInfo) -> String {
    let providers = list(config, &project.providers);
    digest(json!([
        project.id,
        project.name,
        providers,
        limits(&project.limits)
    ]))
}

/// Of the fields of a key's form, its project by id.
pub(super) fn key(config: &Config, key: &KeyInfo, project: Option<i64>) -> String {
    let providers = list(config, &key.providers);
    digest(json!([
        key.id,
        key.label,
        providers,
        project,
        limits(&key.limits),
        key.expires_at
    ]))
}

/// The limits as a set, as the listings give them.
fn limits(texts: &[String]) -> Value {
    json!(texts.iter().collect::<BTreeSet<_>>())
}

/// A provider list as a set; one that cannot be read is like no list.
fn list(config: &Config, stored: &Option<Vec<String>>) -> Value {
    if fields::unreadable(config, stored) {
        return json!(false);
    }
    json!(
        stored
            .as_ref()
            .map(|list| list.iter().collect::<BTreeSet<_>>())
    )
}

/// JSON keeps each value apart from the next, whatever its text.
fn digest(shown: Value) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(shown.to_string()))
}
