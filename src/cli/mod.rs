//! The command line. Nearly every command is one call to the running
//! gateway; for those this side never opens the database or a key file.

mod account;
mod alerts;
mod ask;
mod backup;
mod config;
mod csv;
mod health;
mod key;
mod login;
mod master_key;
mod output;
mod project;
mod refused;
mod reload;
mod report;
mod requests;
mod ui;

use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand};

use crate::admin::PROJECT_NAME_RULE;
use crate::admin::client::{Client, ClientError};
use crate::admin::{NewParallel, Uncounted};
use crate::config::ConfigError;
use crate::paths::{Home, HomeError};

const SECRET_USAGE: &str = "\
torii: usage: torii account add <provider> <name>
              torii account replace <id>
the secret is read from stdin, never from the command line; <id> is the number that
`torii account list` shows";

const ACCOUNT_DELETE_USAGE: &str = "torii: usage: torii account delete <id> [--yes]";

const ACCOUNT_TEST_USAGE: &str = "torii: usage: torii account test <id> [--json]";

const KEY_USAGE: &str = "\
torii: usage: torii key create <label> [--project NAME] [--providers a,b] [--limit RULE]...
                               [--expires 30d|2027-03-01]
              torii key list [--json]
              torii key edit <id> [--label NEW] [--project NAME] [--providers a,b | --all-providers]
                                  [--expires 30d|2027-03-01 | --no-expiry]
              torii key replace|delete <id> [--yes]
              torii key enable|disable <id>
              torii key limit <id> [RULE]...
              torii key uncounted <id> allow|refuse
              torii key parallel <id> <n>|default
<id> is the number that `torii key list` shows, never a key; `edit` needs at least one option";

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("cannot read the secret from stdin; it must be text usable in a header")]
    Stdin,
    #[error("`provider` is not configured")]
    Provider,
    #[error("{}", PROJECT_NAME_RULE)]
    ProjectName,
    #[error(
        "port {0} on this machine is in use, perhaps by another sign-in; end that one, or \
         use --device-code"
    )]
    CallbackPort(u16),
    #[error(
        "the running gateway is an older version that does not know this command; restart it \
         with this one"
    )]
    OlderGateway,
    #[error("{0}")]
    TestFailed(String),
    #[error("the reply cannot be written as JSON")]
    Json,
    #[error("cannot write to stdout")]
    Stdout,
    #[error("nothing was changed")]
    Declined,
    #[error("the sign-in was refused in the browser")]
    BrowserRefused,
    #[error("the browser did not come back within 15 minutes; start the sign-in again")]
    BrowserLate,
    /// The gateway's own message.
    #[error("{0}\nthe config in use is unchanged")]
    NotReloaded(String),
}

#[derive(Parser)]
#[command(
    name = "torii",
    version = crate::VERSION,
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
    /// Manage projects, which gateway keys belong to
    #[command(subcommand)]
    Project(project::ProjectCommand),
    /// Manage provider accounts
    #[command(subcommand)]
    Account(account::AccountCommand),
    /// Make a master key, or reset a lost one
    #[command(subcommand)]
    MasterKey(master_key::MasterKeyCommand),
    /// Copy the database and the config into a new folder, torii running or not
    Backup(backup::BackupArgs),
    /// Show each account and what it did today
    Status(output::Format),
    /// Show usage totals
    Usage(report::UsageArgs),
    /// Show which keys were refused, why and how often
    Refused(refused::RefusedArgs),
    /// Show how often each account fails, why, and how soon it replies
    Health(health::HealthArgs),
    /// List single requests, the newest first
    Requests(requests::RequestsArgs),
    /// Try out the alerts
    #[command(subcommand)]
    Alerts(alerts::AlertsCommand),
    /// Try out the config file
    #[command(subcommand)]
    Config(config::ConfigCommand),
    /// Apply the config file to the running gateway
    Reload,
    /// Get a one-time link that signs in to the web UI
    Ui,
}

/// The command in `args`, or the exit code after saying why there is none.
pub fn parse(args: Vec<String>) -> Result<Command, ExitCode> {
    let takes_secret = args
        .windows(2)
        .any(|pair| pair[0] == "account" && (pair[1] == "add" || pair[1] == "replace"));
    let of_account = |word: &str| {
        let mut pairs = args.windows(2);
        pairs.any(|pair| pair[0] == "account" && pair[1] == word)
    };
    let (deletes_account, tests_account) = (of_account("delete"), of_account("test"));
    let mut words = args
        .iter()
        .filter(|arg| !arg.starts_with('-') && *arg != "help");
    let first = words.next().map(String::as_str);
    let (of_keys, of_requests) = (first == Some("key"), first == Some("requests"));
    let error = match Cli::try_parse_from(std::iter::once("torii".to_string()).chain(args)) {
        Ok(cli) => return Ok(cli.command),
        Err(error) => error,
    };
    let asked_for_help = matches!(
        error.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    );
    // The parser quotes what it did not expect, which here may be a secret.
    if takes_secret && !asked_for_help {
        eprintln!("{SECRET_USAGE}");
        return Err(ExitCode::from(2));
    }
    // A secret typed where an id belongs, or beside it, would be quoted too.
    if deletes_account && !asked_for_help {
        eprintln!("{ACCOUNT_DELETE_USAGE}");
        return Err(ExitCode::from(2));
    }
    if tests_account && !asked_for_help {
        eprintln!("{ACCOUNT_TEST_USAGE}");
        return Err(ExitCode::from(2));
    }
    // A key pasted where an id belongs would be quoted too. The help that
    // clap gives for a command without its subcommand quotes nothing.
    let bare = error.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand;
    if of_keys && !asked_for_help && !bare {
        eprintln!("{KEY_USAGE}");
        return Err(ExitCode::from(2));
    }
    if of_requests && !asked_for_help {
        eprintln!("{}", requests::USAGE);
        return Err(ExitCode::from(2));
    }
    // Nothing is left to do if the message cannot be written.
    let _ = error.print();
    Err(ExitCode::from(if asked_for_help { 0 } else { 2 }))
}

/// Runs a command other than `serve`, which the caller handles.
pub async fn run(command: Command, home: &Home) -> ExitCode {
    // It works without a gateway, and says itself how it ends.
    if let Command::MasterKey(command) = command {
        return master_key::run(command).await;
    }
    if let Command::Backup(args) = command {
        return backup::run(args);
    }
    if let Command::Alerts(alerts::AlertsCommand::Check(args)) = command {
        return alerts::look(args, home).await;
    }
    let done = match command {
        // It works without a gateway too.
        Command::Config(command) => config::run(command, home).await,
        command => dispatch(command, home).await,
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("torii: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(command: Command, home: &Home) -> Result<(), CliError> {
    home.check_absolute()?;
    let client = Client::connect_to(&home.admin_sock())?;
    match command {
        // Handled by the caller and above.
        Command::Serve | Command::MasterKey(_) | Command::Backup(_) | Command::Config(_) => Ok(()),
        Command::Key(command) => key::run(command, &client).await,
        Command::Project(command) => project::run(command, &client).await,
        Command::Account(command) => account::run(command, &client).await,
        Command::Status(format) => report::status(&format, &client).await,
        Command::Usage(args) => report::usage(args, &client).await,
        Command::Refused(args) => refused::run(args, &client).await,
        Command::Health(args) => health::run(args, &client).await,
        Command::Requests(args) => requests::run(args, &client).await,
        Command::Alerts(command) => alerts::run(command, &client).await,
        Command::Reload => reload::run(&client).await,
        Command::Ui => ui::run(&client).await,
    }
}

fn warn(warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
}

/// What a gateway from before a command says of its route.
fn older(error: ClientError) -> CliError {
    match error {
        ClientError::Refused(said) if said == "no such route" => CliError::OlderGateway,
        other => other.into(),
    }
}

/// The cap that `parallel` takes: a number, which the gateway judges, or
/// `default` for the config's.
fn cap(text: &str) -> Result<NewParallel, String> {
    let parallel = match text {
        "default" => None,
        text => Some(
            text.parse()
                .map_err(|_| "a number or `default`".to_string())?,
        ),
    };
    Ok(NewParallel { parallel })
}

fn cap_cell(cap: Option<u32>) -> String {
    cap.map_or("-".to_string(), |cap| cap.to_string())
}

/// A provider list as a listing shows it; `None` allows all of them.
fn providers_cell(providers: Option<Vec<String>>) -> String {
    match providers {
        None => "all".to_string(),
        Some(list) if list.is_empty() => "none".to_string(),
        Some(list) => list.join(","),
    }
}

fn limits_cell(limits: Vec<String>) -> String {
    match limits.is_empty() {
        true => "-".to_string(),
        // Spaces, so the cell can be typed back into a `limit` command.
        false => limits.join(" "),
    }
}

/// The setting as the command line writes it: `allow` or `refuse`.
fn uncounted_setting(value: &str) -> Uncounted {
    match value {
        "refuse" => Uncounted::Refuse,
        _ => Uncounted::Allow,
    }
}

/// The last column of a listing: what the setting does now.
fn uncounted_cell(uncounted: Uncounted, stopped_until: Option<&str>) -> String {
    match (uncounted, stopped_until) {
        (_, Some(until)) => format!("stopped until {until}"),
        (Uncounted::Refuse, None) => "refuse".to_string(),
        (Uncounted::Allow, None) => "allow".to_string(),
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
