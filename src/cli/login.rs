//! `torii account login`: with the browser of this machine, or with a code. For
//! a code it starts a sign-in, shows the code, and asks the gateway again after
//! each interval until it ends. Stopping the command ends it either way, and
//! nothing is stored before the last answer.

pub(super) mod browser;

use std::time::Duration;

use hyper::Method;

use super::CliError;
use crate::admin::client::Client;
use crate::admin::{NewLogin, PolledLogin, StartedLogin};

pub(super) async fn with_code(
    provider: String,
    name: String,
    client: &Client,
) -> Result<(), CliError> {
    let new = NewLogin { provider, name };
    let started: StartedLogin = client.send(Method::POST, "/logins", &new).await?;
    println!(
        "Open {} and enter the code {}",
        started.url, started.user_code
    );
    println!("The code is valid for 15 minutes. Go on only if you started this sign-in yourself.");
    let target = format!("/logins/{}/poll", started.id);
    let mut wait = started.interval_secs;
    loop {
        // An interval of 0 is taken as a second.
        tokio::time::sleep(Duration::from_secs(wait.max(1))).await;
        let polled: PolledLogin = client.post(&target).await?;
        if polled.state == "done" {
            if let Some(id) = polled.account_id {
                eprintln!("signed in as account {id}");
            }
            return Ok(());
        }
        wait = polled.interval_secs.unwrap_or(wait);
    }
}
