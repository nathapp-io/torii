//! `torii account`.

use std::io::{BufRead, IsTerminal};

use clap::Subcommand;
use hyper::Method;
use zeroize::Zeroizing;

use super::output::{Format, print};
use super::{CliError, ask, older, table};
use crate::admin::client::Client;
use crate::admin::{AccountInfo, Done, NewAccount, NewOrder, NewSecret, Tested, Verdict};

#[derive(Subcommand)]
pub enum AccountCommand {
    /// Add an account; its secret is one line on stdin
    Add {
        provider: String,
        name: String,
    },
    /// Sign in with a ChatGPT account, in the browser of this machine
    Login {
        /// `openai-codex` needs no config
        provider: String,
        /// Signing in again under a name replaces its sign-in
        #[arg(default_value = "main")]
        name: String,
        /// Enter a code in a browser on any machine instead
        #[arg(long)]
        device_code: bool,
        /// For tests: OpenAI sends the browser back to this port only
        #[arg(long, hide = true, default_value_t = 1455)]
        callback_port: u16,
    },
    /// Give an account a new secret, one line on stdin, and enable it
    Replace {
        id: i64,
    },
    /// Delete an account for good
    Delete {
        id: i64,
        /// Do not ask first
        #[arg(long)]
        yes: bool,
    },
    /// List the accounts
    List(Format),
    /// Send one request with its secret, to the provider's `test_path`
    Test {
        id: i64,
        #[command(flatten)]
        format: Format,
    },
    /// Enable an account and end its cooldown
    Enable {
        id: i64,
    },
    Disable {
        id: i64,
    },
    /// Set the order a provider's accounts are tried in
    Order {
        provider: String,
        #[arg(required = true)]
        names: Vec<String>,
    },
}

pub(super) async fn run(command: AccountCommand, client: &Client) -> Result<(), CliError> {
    match command {
        AccountCommand::Add { provider, name } => {
            let new = NewAccount {
                provider,
                name,
                secret: read_secret()?,
            };
            let added: AccountInfo = client.send(Method::POST, "/accounts", &new).await?;
            eprintln!("added account {}", added.id);
        }
        AccountCommand::Login {
            provider,
            name,
            device_code: true,
            ..
        } => return super::login::with_code(provider, name, client).await,
        AccountCommand::Login {
            provider,
            name,
            callback_port,
            ..
        } => return super::login::browser::run(provider, name, callback_port, client).await,
        AccountCommand::Replace { id } => {
            let new = NewSecret {
                secret: read_secret()?,
            };
            let target = format!("/accounts/{id}/secret");
            client.send::<Done>(Method::PUT, &target, &new).await?;
            eprintln!("replaced the secret of account {id}");
        }
        AccountCommand::Delete { id, yes } => {
            if ask::needed(yes)
                && let Some(account) = named(client, id).await?
            {
                ask::confirm(&format!("Delete {account} for good?"))?;
            }
            client.delete::<Done>(&format!("/accounts/{id}")).await?;
        }
        AccountCommand::List(format) => list(&format, client).await?,
        AccountCommand::Test { id, format } => test(client, id, &format).await?,
        AccountCommand::Enable { id } => {
            let target = format!("/accounts/{id}/enable");
            client.post::<Done>(&target).await?;
        }
        AccountCommand::Disable { id } => {
            let target = format!("/accounts/{id}/disable");
            client.post::<Done>(&target).await?;
        }
        AccountCommand::Order { provider, names } => {
            // It goes into the path, so it must look like a provider id.
            let id = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
            if provider.is_empty() || !provider.chars().all(id) {
                return Err(CliError::Provider);
            }
            let target = format!("/providers/{provider}/order");
            let new = NewOrder { names };
            client.send::<Done>(Method::PUT, &target, &new).await?;
        }
    }
    Ok(())
}

/// Fails unless the account works, so that a script can tell.
async fn test(client: &Client, id: i64, format: &Format) -> Result<(), CliError> {
    let target = format!("/accounts/{id}/test");
    let tested: Tested = client.post(&target).await.map_err(older)?;
    let printed = format.printed(&tested)?;
    let came = match tested.status {
        Some(status) => format!("the provider answered {status} in {} ms", tested.latency_ms),
        None => format!("no answer after {} ms", tested.latency_ms),
    };
    let what = match tested.verdict {
        Verdict::Works => {
            if !printed {
                println!("account {id} works: {came}");
            }
            return Ok(());
        }
        Verdict::Refused => format!("its secret, sent in `{}`, was refused", tested.sent_in),
        Verdict::OutOfQuota => "it is out of quota".to_string(),
        Verdict::Unexpected => "unexpected answer".to_string(),
        Verdict::NotReached => "the provider was not reached".to_string(),
    };
    // A good secret in a header that the provider does not read looks bad.
    let hint = match tested.verdict == Verdict::Refused && tested.mirrored {
        true => "\nif the provider reads its key from another header, set `auth` in the config",
        false => "",
    };
    let said = format!("account {id}: {what}: {came}{hint}");
    Err(CliError::TestFailed(said))
}

/// The account as a question names it. One that is not there is left for the
/// gateway to refuse.
async fn named(client: &Client, id: i64) -> Result<Option<String>, CliError> {
    let accounts: Vec<AccountInfo> = client.get("/accounts").await?;
    let found = accounts.into_iter().find(|account| account.id == id);
    Ok(found.map(|a| format!("account {id} \"{}\" of provider \"{}\"", a.name, a.provider)))
}

/// One line from stdin without its line ending, typed unseen at a terminal. The
/// gateway judges it.
fn read_secret() -> Result<Zeroizing<String>, CliError> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("secret (typing is not shown), then Enter: ");
        let typed = rpassword::read_password();
        // The Enter was not echoed either.
        eprintln!();
        return typed.map(Zeroizing::new).map_err(|_| CliError::Stdin);
    }
    let mut line = Zeroizing::new(String::new());
    stdin
        .lock()
        .read_line(&mut line)
        .map_err(|_| CliError::Stdin)?;
    let line = line.strip_suffix('\n').unwrap_or(&line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    Ok(Zeroizing::new(line.to_string()))
}

async fn list(format: &Format, client: &Client) -> Result<(), CliError> {
    let accounts: Vec<AccountInfo> = client.get("/accounts").await?;
    if format.printed(&accounts)? {
        return Ok(());
    }
    let rows: Vec<_> = accounts.into_iter().map(cells).collect();
    let header = ["ID", "PROVIDER", "NAME", "STATE", "UNTIL", "REASON"];
    print(&table(header, &rows, "there are no accounts"))?;
    Ok(())
}

/// The columns every listing of accounts starts with.
pub(super) fn cells(account: AccountInfo) -> [String; 6] {
    let dash = |value: Option<String>| value.unwrap_or_else(|| "-".to_string());
    [
        account.id.to_string(),
        account.provider,
        account.name,
        account.state,
        dash(account.until),
        dash(account.reason),
    ]
}
