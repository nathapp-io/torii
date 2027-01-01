//! `torii master-key`. `new` runs on its own: no gateway, home or file.
//! `reset` works on the database itself, set up as `serve` is, since the
//! gateway it would ask cannot start without the key.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;

use super::table;
use crate::Setup;
use crate::reset::{KeySource, Outcome, reset};
use crate::rotate::{Rotated, rotate};
use crate::secret::MasterKey;
use crate::store::AccountKind;

/// What a run that was not told to discard anything ends with.
const DRY_RUN: u8 = 2;

#[derive(Subcommand)]
pub enum MasterKeyCommand {
    /// Print a new master key; nothing is stored
    New,
    /// Give the database a new key; every account is kept
    #[command(long_about = "\
Give the database a new master key. Every account is kept with its secret, which \
is sealed with the new key and tied to its account: copied into the row of \
another one it does not open.

Stop torii first, with PostgreSQL every instance, and run this with the \
environment `serve` runs with. All of it happens or nothing. On SQLite a copy of \
the database is made first. The old key is kept, as the copies and backups made \
before need it. Afterwards a torii from before this command does not start on \
the database.")]
    Rotate {
        /// The file with the new key, where TORII_MASTER_KEY_FILE names the old one
        #[arg(long, value_name = "PATH")]
        new_key_file: Option<PathBuf>,
    },
    /// For a lost key: give the database the key torii has now, discarding
    /// the secrets that key cannot open
    #[command(long_about = "\
For a lost master key. The database takes the key torii has now; each account \
whose secret that key cannot open loses it and is disabled, and all else is \
kept. `torii account replace` then gives each such account a new secret, and \
`torii account login` signs in again to a ChatGPT account.

Stop torii first, and run this with the environment `serve` runs with. Without \
--discard-secrets it only says what would be lost, and exits with status 2. \
Opening the database may bring its schema up to date, after which an older torii \
refuses it. That happens also without --discard-secrets.")]
    Reset {
        /// Discard the secrets; on SQLite a copy of the database is made first
        #[arg(long)]
        discard_secrets: bool,
    },
}

pub(super) async fn run(command: MasterKeyCommand) -> ExitCode {
    match command {
        MasterKeyCommand::New => {
            // Only the key goes to stdout, so it can be piped.
            println!("{}", MasterKey::generate().to_base64());
            eprintln!("keep it safe; every instance of one database needs this same key");
            ExitCode::SUCCESS
        }
        MasterKeyCommand::Rotate { new_key_file } => match run_rotate(new_key_file).await {
            Ok(rotated) => {
                report_rotated(&rotated);
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("torii: {error:#}");
                ExitCode::FAILURE
            }
        },
        MasterKeyCommand::Reset { discard_secrets } => match run_reset(discard_secrets).await {
            Ok(outcome) if outcome.done => {
                report_done(&outcome);
                ExitCode::SUCCESS
            }
            Ok(outcome) => {
                report_dry_run(&outcome);
                ExitCode::from(DRY_RUN)
            }
            Err(error) => {
                eprintln!("torii: {error:#}");
                ExitCode::FAILURE
            }
        },
    }
}

async fn run_reset(discard: bool) -> anyhow::Result<Outcome> {
    reset(Setup::from_env()?, discard).await
}

async fn run_rotate(new_key_file: Option<PathBuf>) -> anyhow::Result<Rotated> {
    rotate(Setup::from_env()?, new_key_file).await
}

fn report_rotated(rotated: &Rotated) {
    report_database(rotated.database.as_deref());
    match rotated.sealed {
        Some(count) => eprintln!(
            "the database has a new master key; sealed {} anew",
            secrets(count)
        ),
        None => eprintln!("the database had its new master key already; the rest is done now"),
    }
    let (new, old) = (rotated.key_file.display(), rotated.old_key_file.display());
    eprintln!("new master key: {new}; keep a copy of it on another machine");
    eprintln!("old master key: {old}; backups made until now need it, so keep it as long as them");
    if let Some(copy) = &rotated.copy {
        eprintln!(
            "the database as it was, for the old key, is in {}",
            copy.display()
        );
    }
    match (rotated.named, &rotated.database) {
        (true, _) => eprintln!(
            "before you start torii: have TORII_MASTER_KEY_FILE name the new key's file, for \
             every instance"
        ),
        (false, None) => eprintln!(
            "before you start torii: give every other instance of this database the new key's file"
        ),
        (false, Some(_)) => {}
    }
}

/// Which database and which key: a wrong one of either loses what need not be.
fn report_used(outcome: &Outcome) {
    report_database(outcome.database.as_deref());
    let key = outcome.key_file.display();
    match outcome.key_source {
        KeySource::Named => eprintln!("master key: {key} (from TORII_MASTER_KEY_FILE)"),
        KeySource::Home => eprintln!("master key: {key} (from the home directory)"),
        KeySource::New if outcome.done => {
            eprintln!("master key: {key} (a new master key, written now; keep a copy of it)");
        }
        KeySource::New => {
            eprintln!(
                "master key: there is no master key at {key}; a new one would be written there"
            );
        }
    }
}

fn report_database(sqlite: Option<&Path>) {
    match sqlite {
        Some(path) => eprintln!("database: SQLite at {}", path.display()),
        // Its address may hold a password, and is never shown.
        None => eprintln!("database: PostgreSQL, the server the environment names"),
    }
}

fn report_dry_run(outcome: &Outcome) {
    eprintln!("nothing was changed");
    report_used(outcome);
    eprintln!(
        "warning: if the service sets TORII_MASTER_KEY_FILE or other TORII_ variables, set the \
         same ones here, or this may be the wrong key"
    );
    if outcome.rotated {
        eprintln!(
            "warning: the key of this database may only have been changed, with `torii \
             master-key rotate`; look for the newest key first, also on other machines"
        );
    }
    if outcome.damaged {
        eprintln!(
            "warning: the master key check value stored in this database is damaged; restoring \
             the database from a copy may be the better way"
        );
    }
    let losing: Vec<[String; 3]> = outcome
        .accounts
        .iter()
        .filter(|account| outcome.losing.contains(&account.id))
        .map(|account| {
            [
                account.id.to_string(),
                account.provider.clone(),
                account.name.clone(),
            ]
        })
        .collect();
    match (losing.len(), outcome.kept) {
        (0, 1..) => eprintln!("no secret would be discarded: this master key opens every one"),
        (count, kept) => {
            eprintln!("{} would be discarded", secrets(count));
            if kept > 0 {
                eprintln!("{} that this master key opens would be kept", secrets(kept));
            }
        }
    }
    if !losing.is_empty() {
        print!("{}", table(["ID", "PROVIDER", "NAME"], &losing, ""));
    }
    if !outcome.accounts.is_empty() {
        eprintln!(
            "each account without a secret that this master key opens would be disabled until it \
             is given one"
        );
    }
    match outcome.database {
        Some(_) => eprintln!("a copy of the database would be made first"),
        None => eprintln!(
            "stop every instance first, and copy the database, for example with `pg_dump`: \
             torii makes no copy of it"
        ),
    }
    eprintln!("to go on: torii master-key reset --discard-secrets");
}

fn report_done(outcome: &Outcome) {
    report_used(outcome);
    match (outcome.losing.len(), outcome.kept) {
        (0, 0) => eprintln!("there were no secrets to discard"),
        (0, _) => eprintln!("no secret was discarded: this master key opens every one"),
        (count, kept) => {
            eprintln!("discarded {}", secrets(count));
            if kept > 0 {
                eprintln!("{} that this master key opens were kept", secrets(kept));
            }
        }
    }
    if let Some(copy) = &outcome.copy {
        eprintln!("the database as it was is in {}", copy.display());
    }
    if outcome.accounts.is_empty() {
        return;
    }
    eprintln!("start torii, then give each account a new secret with the command shown:");
    let clean = |text: &str| text.replace(char::is_control, "?");
    for account in &outcome.accounts {
        match account.kind {
            AccountKind::ChatGpt => {
                let (provider, name) = (clean(&account.provider), clean(&account.name));
                println!("torii account login {provider} {name}");
            }
            // A comment, so that the line can be pasted as it is.
            AccountKind::ApiKey => {
                let name = clean(&format!("{} {}", account.provider, account.name));
                println!("torii account replace {}  # {name}", account.id);
            }
        }
    }
}

fn secrets(count: usize) -> String {
    match count {
        1 => "1 secret".to_string(),
        count => format!("{count} secrets"),
    }
}
