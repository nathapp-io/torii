//! What is asked before a project is stopped or removed.

use super::Question;
use crate::admin::ProjectInfo;
use crate::store::DEFAULT_PROJECT;

fn keys_of(project: &ProjectInfo) -> String {
    match project.keys {
        1 => "It has 1 key.".to_string(),
        keys => format!("It has {keys} keys."),
    }
}

pub(super) fn disabling(project: &ProjectInfo) -> Question<'static> {
    Question {
        title: format!("Disable the project {}?", project.name),
        lines: vec![
            keys_of(project),
            "Requests with its keys will be refused.".to_string(),
        ],
        button: Some("Disable the project"),
        project: Some(project.id),
        action: format!("projects/{}/disable", project.name),
        back: format!("projects/{}", project.name),
    }
}

/// With no button when the project can never be deleted as it is.
pub(super) fn deleting(project: &ProjectInfo) -> Question<'static> {
    let why_not = if project.name == DEFAULT_PROJECT {
        Some("The project default cannot be deleted.".to_string())
    } else if project.keys > 0 {
        Some(format!(
            "{} Move or delete them first: a project with keys cannot be deleted.",
            keys_of(project)
        ))
    } else {
        None
    };
    Question {
        title: format!("Delete the project {}?", project.name),
        button: why_not.is_none().then_some("Delete the project"),
        project: Some(project.id),
        lines: vec![why_not.unwrap_or_else(|| {
            "This cannot be undone. Its usage stays in the reports.".to_string()
        })],
        action: format!("projects/{}/delete", project.name),
        back: format!("projects/{}", project.name),
    }
}
