//! `torii alerts`.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};

use super::{CliError, older};
use crate::admin::Done;
use crate::admin::client::Client;
use crate::alerts::check::{PATIENCE, check};
use crate::calendar::rfc3339;
use crate::clock::{Clock, SystemClock};
use crate::paths::Home;
use crate::setup::config_file;

#[derive(Subcommand)]
pub enum AlertsCommand {
    /// Run the command of `[alerts]` with a test alert
    Test,
    /// Look from outside whether torii answers, and tell when it does not
    Check(CheckArgs),
}

#[derive(Args)]
pub struct CheckArgs {
    /// Also tell when this folder has no backup from the last 26 hours
    #[arg(long, value_name = "DIR")]
    backups: Option<PathBuf>,
}

/// It works without a gateway. Trouble that it could tell is no failure of it.
pub(super) async fn look(args: CheckArgs, home: &Home) -> ExitCode {
    if let Err(error) = home.check_absolute() {
        eprintln!("torii: {error}");
        return ExitCode::FAILURE;
    }
    let (config, backups) = (config_file(home), args.backups.as_deref());
    let now = SystemClock.now();
    let checked = check(home, &config, backups, now, PATIENCE).await;
    if checked.busy {
        println!("another check is under way");
    }
    if let Some(answers) = checked.answers {
        println!(
            "torii {}",
            if answers {
                "answers"
            } else {
                "does not answer"
            }
        );
    }
    if let Some(backup) = checked.backup {
        println!("{backup}");
    }
    for event in checked.told {
        println!("told: {event}");
    }
    for error in &checked.errors {
        // In the log of a job the line has to say when.
        eprintln!("torii: {} {error}", rfc3339(now));
    }
    ExitCode::from(u8::from(!checked.errors.is_empty()))
}

pub(super) async fn run(command: AlertsCommand, client: &Client) -> Result<(), CliError> {
    match command {
        // Handled by the caller, as it needs no gateway.
        AlertsCommand::Check(_) => {}
        AlertsCommand::Test => {
            client.post::<Done>("/alerts/test").await.map_err(older)?;
            println!("the command ran and reported no failure; look whether the alert has arrived");
        }
    }
    Ok(())
}
