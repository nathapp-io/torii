//! `torii key`.

use clap::{ArgGroup, Subcommand};
use hyper::Method;

use super::output::{Format, print};
use super::{
    CliError, ask, limits_cell, providers_cell, table, uncounted_cell, uncounted_setting, warn,
};
use crate::admin::client::Client;
use crate::admin::{
    CreatedKey, Done, KeyEdit, KeyInfo, NewKey, NewLimits, NewParallel, NewUncounted, Warnings,
};

#[derive(Subcommand)]
pub enum KeyCommand {
    /// Create a key and print it once
    Create {
        label: String,
        /// The project the key belongs to; `default` when absent
        #[arg(long)]
        project: Option<String>,
        /// Providers the key may use; all of them when absent
        #[arg(long, value_delimiter = ',')]
        providers: Option<Vec<String>>,
        /// A rule such as day:requests=500; may be repeated
        #[arg(long = "limit", value_name = "RULE")]
        limits: Vec<String>,
        /// Until when it works: 30d, or up to a date such as 2027-03-01 (UTC)
        #[arg(long, value_name = "WHEN")]
        expires: Option<String>,
    },
    /// List the keys
    List(Format),
    /// Rename a key, move it, change its providers or until when it works
    #[command(group(ArgGroup::new("change").required(true).multiple(true)))]
    Edit {
        id: i64,
        #[arg(long, value_name = "NEW", group = "change")]
        label: Option<String>,
        #[arg(long, group = "change")]
        project: Option<String>,
        #[arg(long, value_delimiter = ',', group = "change")]
        providers: Option<Vec<String>>,
        /// Let the key use every provider its project allows
        #[arg(long, group = "change", conflicts_with = "providers")]
        all_providers: bool,
        /// Until when it works: 30d, or up to a date such as 2027-03-01 (UTC)
        #[arg(long, value_name = "WHEN", group = "change")]
        expires: Option<String>,
        /// Let the key work for ever
        #[arg(long, group = "change", conflicts_with = "expires")]
        no_expiry: bool,
    },
    /// Give a key a new secret, print it once and drop the old one
    Replace {
        id: i64,
        /// Do not ask first
        #[arg(long)]
        yes: bool,
    },
    /// Delete a key for good
    Delete {
        id: i64,
        /// Do not ask first
        #[arg(long)]
        yes: bool,
    },
    Enable {
        id: i64,
    },
    Disable {
        id: i64,
    },
    /// Replace a key's limit rules; none clears them
    Limit {
        id: i64,
        #[arg(value_name = "RULE")]
        rules: Vec<String>,
    },
    /// Stop the key when a request cannot be counted, or let it go on
    Uncounted {
        id: i64,
        #[arg(value_parser = ["allow", "refuse"])]
        setting: String,
    },
    /// Let the key have at most <n> requests under way; `default` is the config's cap
    Parallel {
        id: i64,
        #[arg(value_name = "n|default", value_parser = super::cap)]
        cap: NewParallel,
    },
}

pub(super) async fn run(command: KeyCommand, client: &Client) -> Result<(), CliError> {
    match command {
        KeyCommand::Create {
            label,
            project,
            providers,
            limits,
            expires,
        } => {
            let new = NewKey {
                label,
                project,
                providers,
                limits,
                expires,
            };
            let created: CreatedKey = client.send(Method::POST, "/keys", &new).await?;
            show(&created);
            warn(&created.warnings);
        }
        KeyCommand::List(format) => list(&format, client).await?,
        KeyCommand::Edit {
            id,
            label,
            project,
            providers,
            all_providers,
            expires,
            no_expiry,
        } => {
            let edit = KeyEdit {
                label,
                project,
                providers,
                all_providers,
                expires,
                no_expiry,
            };
            let target = format!("/keys/{id}");
            client.send::<Done>(Method::PATCH, &target, &edit).await?;
        }
        KeyCommand::Replace { id, yes } => {
            if ask::needed(yes)
                && let Some(key) = named(client, id).await?
            {
                ask::confirm(&format!(
                    "Replace {key}? The old key stops working at once."
                ))?;
            }
            let target = format!("/keys/{id}/replace");
            let replaced: CreatedKey = client.post(&target).await?;
            show(&replaced);
            eprintln!("the old key no longer works");
            warn(&replaced.warnings);
        }
        KeyCommand::Delete { id, yes } => {
            if ask::needed(yes)
                && let Some(key) = named(client, id).await?
            {
                ask::confirm(&format!("Delete {key} for good?"))?;
            }
            client.delete::<Done>(&format!("/keys/{id}")).await?;
        }
        KeyCommand::Enable { id } => {
            let target = format!("/keys/{id}/enable");
            warn(&client.post::<Warnings>(&target).await?.warnings);
        }
        KeyCommand::Disable { id } => {
            client.post::<Done>(&format!("/keys/{id}/disable")).await?;
        }
        KeyCommand::Limit { id, rules } => {
            let target = format!("/keys/{id}/limits");
            let new = NewLimits { limits: rules };
            let set: Warnings = client.send(Method::PUT, &target, &new).await?;
            warn(&set.warnings);
        }
        KeyCommand::Parallel { id, cap } => {
            let target = format!("/keys/{id}/parallel");
            let set = client.send::<Done>(Method::PUT, &target, &cap).await;
            set.map_err(super::older)?;
        }
        KeyCommand::Uncounted { id, setting } => {
            let target = format!("/keys/{id}/uncounted");
            let new = NewUncounted {
                uncounted: uncounted_setting(&setting),
            };
            let set: Warnings = client.send(Method::PUT, &target, &new).await?;
            warn(&set.warnings);
        }
    }
    Ok(())
}

/// The key as a question names it. One that is not there is left for the
/// gateway to refuse.
async fn named(client: &Client, id: i64) -> Result<Option<String>, CliError> {
    let keys: Vec<KeyInfo> = client.get("/keys").await?;
    let found = keys.into_iter().find(|key| key.id == id);
    Ok(found.map(|key| format!("key {id} \"{}\" in project \"{}\"", key.label, key.project)))
}

/// Only the key goes to stdout, so it can be piped.
fn show(created: &CreatedKey) {
    println!("{}", created.key);
    eprintln!("shown once; store it now");
}

async fn list(format: &Format, client: &Client) -> Result<(), CliError> {
    let keys: Vec<KeyInfo> = client.get("/keys").await?;
    if format.printed(&keys)? {
        return Ok(());
    }
    let rows: Vec<_> = keys
        .into_iter()
        .map(|key| {
            let enabled = if key.enabled { "yes" } else { "no" };
            let uncounted = uncounted_cell(key.uncounted, key.stopped_until.as_deref());
            let expires = match (key.expires_at, key.expired) {
                (None, _) => "-".to_string(),
                (Some(at), false) => at,
                (Some(at), true) => format!("expired {at}"),
            };
            [
                key.id.to_string(),
                key.label,
                enabled.to_string(),
                providers_cell(key.providers),
                limits_cell(key.limits),
                key.project,
                uncounted,
                super::cap_cell(key.parallel),
                expires,
                key.last_used.unwrap_or_else(|| "-".to_string()),
            ]
        })
        .collect();
    let header = [
        "ID",
        "LABEL",
        "ENABLED",
        "PROVIDERS",
        "LIMITS",
        "PROJECT",
        "UNCOUNTED",
        "PARALLEL",
        "EXPIRES",
        "LAST_USED",
    ];
    print(&table(header, &rows, "there are no keys"))?;
    Ok(())
}
