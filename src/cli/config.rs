//! `torii config`.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};

use super::output::print;
use super::{CliError, warn};
use crate::admin::client::{Client, ClientError};
use crate::admin::{AccountInfo, RequestInfo};
use crate::config::Config;
use crate::paths::Home;
use crate::setup::config_file;

/// The latest requests, for the models in use.
const LATEST: &str = "/requests?since=7d&last=1000";

#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Say whether the config file is good, and change nothing
    Check(CheckArgs),
}

#[derive(Args)]
pub struct CheckArgs {
    /// Another file than the one that torii reads
    file: Option<PathBuf>,
}

/// It works without a gateway. One that runs is asked what it has and serves,
/// which the file is then compared with.
pub(super) async fn run(command: ConfigCommand, home: &Home) -> Result<(), CliError> {
    let ConfigCommand::Check(CheckArgs { file }) = command;
    home.check_absolute()?;
    let config = Config::load(&file.unwrap_or_else(|| config_file(home)))?;
    let mut warnings: Vec<String> = config.open_paths_warning().into_iter().collect();
    warnings.extend(no_program(&config));
    match compared(&config, home).await {
        Ok(found) => warnings.extend(found),
        Err(_) => eprintln!(
            "no running torii answered, so the file was not compared with its accounts and requests"
        ),
    }
    warn(&warnings);
    print("the config is good\n")
}

/// The command is not run, only looked at.
fn no_program(config: &Config) -> Option<String> {
    let program = config.alerts.command.as_ref()?.first()?;
    let runs = Path::new(program)
        .metadata()
        .is_ok_and(|found| found.is_file() && found.permissions().mode() & 0o111 != 0);
    (!runs).then(|| {
        "the program of `alerts.command` is not there or cannot be run, so no alert would be told"
            .to_string()
    })
}

async fn compared(config: &Config, home: &Home) -> Result<Vec<String>, ClientError> {
    let client = Client::connect_to(&home.admin_sock())?;
    let accounts: Vec<AccountInfo> = client.get("/accounts").await?;
    let requests: Vec<RequestInfo> = client.get_report(LATEST).await?;
    Ok(left_out(config, &accounts)
        .into_iter()
        .chain(unpriced(config, &requests))
        .collect())
}

/// The providers that have an account and no table in the file.
fn left_out(config: &Config, accounts: &[AccountInfo]) -> Option<String> {
    let providers = accounts.iter().map(|account| account.provider.as_str());
    let missing: BTreeSet<&str> = providers
        .filter(|provider| !config.providers.contains_key(*provider))
        .collect();
    (!missing.is_empty()).then(|| {
        let names = missing.into_iter().collect::<Vec<_>>().join(", ");
        format!("there are accounts for {names}, which the config does not have")
    })
}

/// The models whose latest requests have no cost and would go on without one.
/// Not those of a provider without any price: that may be meant, as for a
/// subscription.
fn unpriced(config: &Config, requests: &[RequestInfo]) -> Vec<String> {
    let mut without: BTreeSet<(&str, &str)> = BTreeSet::new();
    for request in requests {
        let Some(model) = request.model.as_deref() else {
            continue;
        };
        let prices = config.providers.get(&request.provider);
        let prices = prices.map(|provider| &provider.prices);
        let lacks = prices.is_some_and(|known| !known.is_empty() && !known.contains_key(model));
        if lacks && request.tokens.is_some() && request.cost_usd.is_none() {
            without.insert((&request.provider, model));
        }
    }
    let each = without.into_iter().map(|(provider, model)| {
        // The provider chose the name.
        let model = model.replace(char::is_control, "?");
        format!("{provider} has no price for {model}, which was used in the last 7 days")
    });
    each.collect()
}
