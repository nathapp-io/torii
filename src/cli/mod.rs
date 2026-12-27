//! The command line. Every command but `serve` and `master-key` is one call to
//! the running gateway; this side never opens the database or a key file.

mod account;
mod key;
mod master_key;
mod report;

use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand};

use crate::admin::client::{Client, ClientError};
use crate::paths::{Home, HomeError};

const SECRET_USAGE: &str = "torii: usage: torii account add <provider> <name>\n\
                            the secret is read from stdin, never from the command line";

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("cannot read the secret from stdin; it must be text usable in a header")]
    Stdin,
    #[error("`provider` is not configured")]
    Provider,
}

#[derive(Parser)]
#[command(
    name = "torii",
    about = "A pass-through gateway between tools and LLM providers",
    override_usage = "torii serve\n       torii <COMMAND>"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the gateway
    Serve,
    /// Manage gateway keys
    #[command(subcommand)]
    Key(key::KeyCommand),
    /// Manage provider accounts
    #[command(subcommand)]
    Account(account::AccountCommand),
    /// Make a master key
    #[command(subcommand)]
    MasterKey(master_key::MasterKeyCommand),
    /// Show each account and what it did today
    Status,
    /// Show usage totals
    Usage(report::UsageArgs),
}

/// The command in `args`, or the exit code after saying why there is none.
pub fn parse(args: Vec<String>) -> Result<Command, ExitCode> {
    let adds_account = args.windows(2).any(|pair| pair == ["account", "add"]);
    let error = match Cli::try_parse_from(std::iter::once("torii".to_string()).chain(args)) {
        Ok(cli) => return Ok(cli.command),
        Err(error) => error,
    };
    let asked_for_help = error.kind() == ErrorKind::DisplayHelp;
    // The parser quotes what it did not expect, which here may be a secret.
    if adds_account && !asked_for_help {
        eprintln!("{SECRET_USAGE}");
        return Err(ExitCode::from(2));
    }
    // Nothing is left to do if the message cannot be written.
    let _ = error.print();
    Err(ExitCode::from(if asked_for_help { 0 } else { 2 }))
}

/// Runs a command other than `serve`, which the caller handles.
pub async fn run(command: Command, home: &Home) -> ExitCode {
    match dispatch(command, home).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("torii: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(command: Command, home: &Home) -> Result<(), CliError> {
    // It needs neither a home nor a gateway.
    if let Command::MasterKey(command) = command {
        master_key::run(command);
        return Ok(());
    }
    home.check_absolute()?;
    let client = Client::connect_to(&home.admin_sock())?;
    match command {
        // Handled by the caller and above.
        Command::Serve | Command::MasterKey(_) => Ok(()),
        Command::Key(command) => key::run(command, &client).await,
        Command::Account(command) => account::run(command, &client).await,
        Command::Status => report::status(&client).await,
        Command::Usage(args) => report::usage(args, &client).await,
    }
}

/// A plain table with a header row, columns aligned with spaces; or `none` when
/// there are no rows. Control characters are replaced, because some cells hold
/// text a provider or a caller chose.
fn table<const N: usize>(header: [&str; N], rows: &[[String; N]], none: &str) -> String {
    if rows.is_empty() {
        return format!("{none}\n");
    }
    let clean = |cell: &str| cell.replace(char::is_control, "?");
    let mut lines = vec![header.map(String::from)];
    lines.extend(rows.iter().map(|row| row.each_ref().map(|c| clean(c))));
    let mut widths = [0; N];
    for line in &lines {
        for (width, cell) in widths.iter_mut().zip(line) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut text = String::new();
    for line in &lines {
        let cells = line.iter().zip(widths);
        let padded: Vec<String> = cells.map(|(c, w)| format!("{c:<w$}")).collect();
        text.push_str(padded.join("  ").trim_end());
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::table;

    #[test]
    fn columns_are_aligned_and_control_characters_replaced() {
        let rows = [
            ["a\u{1b}[31m".to_string(), "1".to_string()],
            ["b\nc".to_string(), "22".to_string()],
        ];

        let text = table(["NAME", "N"], &rows, "none");

        assert_eq!(text, "NAME    N\na?[31m  1\nb?c     22\n");
        assert_eq!(table(["NAME"], &[], "there are none"), "there are none\n");
    }
}
