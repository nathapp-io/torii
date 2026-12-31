//! `torii alerts`.

use clap::Subcommand;

use super::{CliError, older};
use crate::admin::Done;
use crate::admin::client::Client;

#[derive(Subcommand)]
pub enum AlertsCommand {
    /// Run the command of `[alerts]` with a test alert
    Test,
}

pub(super) async fn run(command: AlertsCommand, client: &Client) -> Result<(), CliError> {
    match command {
        AlertsCommand::Test => {
            client.post::<Done>("/alerts/test").await.map_err(older)?;
            println!("the command ran and reported no failure; look whether the alert has arrived");
        }
    }
    Ok(())
}
