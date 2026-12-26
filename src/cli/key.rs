//! `torii key`.

use clap::Subcommand;
use hyper::Method;

use super::{CliError, table};
use crate::admin::client::Client;
use crate::admin::{CreatedKey, Done, KeyInfo, NewKey, NewLimits, Warnings};

#[derive(Subcommand)]
pub enum KeyCommand {
    /// Create a key and print it once
    Create {
        label: String,
        /// Providers the key may use; all of them when absent
        #[arg(long, value_delimiter = ',')]
        providers: Option<Vec<String>>,
        /// A rule such as day:requests=500; may be repeated
        #[arg(long = "limit", value_name = "RULE")]
        limits: Vec<String>,
    },
    /// List the keys
    List,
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
}

pub(super) async fn run(command: KeyCommand, client: &Client) -> Result<(), CliError> {
    match command {
        KeyCommand::Create {
            label,
            providers,
            limits,
        } => {
            let new = NewKey {
                label,
                providers,
                limits,
            };
            let created: CreatedKey = client.send(Method::POST, "/keys", &new).await?;
            // Only the key goes to stdout, so it can be piped.
            println!("{}", created.key);
            eprintln!("shown once; store it now");
            warn(&created.warnings);
        }
        KeyCommand::List => list(client).await?,
        KeyCommand::Enable { id } => {
            client.post::<Done>(&format!("/keys/{id}/enable")).await?;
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
    }
    Ok(())
}

fn warn(warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
}

async fn list(client: &Client) -> Result<(), CliError> {
    let keys: Vec<KeyInfo> = client.get("/keys").await?;
    let rows: Vec<_> = keys
        .into_iter()
        .map(|key| {
            let providers = match key.providers {
                None => "all".to_string(),
                Some(list) if list.is_empty() => "none".to_string(),
                Some(list) => list.join(","),
            };
            let limits = match key.limits.is_empty() {
                true => "-".to_string(),
                // Spaces, so the cell can be typed back into `key limit`.
                false => key.limits.join(" "),
            };
            let enabled = if key.enabled { "yes" } else { "no" };
            [
                key.id.to_string(),
                key.label,
                enabled.to_string(),
                providers,
                limits,
            ]
        })
        .collect();
    let header = ["ID", "LABEL", "ENABLED", "PROVIDERS", "LIMITS"];
    print!("{}", table(header, &rows, "there are no keys"));
    Ok(())
}
