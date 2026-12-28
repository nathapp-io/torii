//! `torii reload`: has the running gateway take the config file as it is now.

use super::CliError;
use crate::admin::client::{Client, ClientError};
use crate::live::Changes;

pub(super) async fn run(client: &Client) -> Result<(), CliError> {
    let changes: Changes = client.post("/reload").await.map_err(|error| match error {
        // Only an answer says that nothing was applied.
        ClientError::Refused(message) => CliError::NotReloaded(message),
        other => other.into(),
    })?;
    print!("{}", listed(&changes));
    Ok(())
}

/// A line for what was added, one for each changed provider, one for what was
/// removed, one for the changed settings and one for the web UI.
fn listed(changes: &Changes) -> String {
    if *changes == Changes::default() {
        return "nothing changed\n".to_string();
    }
    let line = |label: &str, ids: &[String]| {
        (!ids.is_empty()).then(|| format!("{label}: {}\n", ids.join(", ")))
    };
    let changed = changes.changed.iter().map(|provider| {
        let settings = provider.settings.join(", ");
        format!("changed: {} ({settings})\n", provider.id)
    });
    let added = line("added", &changes.added).into_iter();
    let removed = line("removed", &changes.removed);
    let settings = line("settings", &changes.settings);
    let ui = changes.ui.map(|ui| format!("ui: {}\n", ui.word()));
    added
        .chain(changed)
        .chain(removed)
        .chain(settings)
        .chain(ui)
        .collect()
}
