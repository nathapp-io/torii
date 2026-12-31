//! `torii backup`. It works on the files, set up as `serve` is, so that it
//! does its work also while no gateway runs.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use crate::Setup;
use crate::backup::{Backup, Options, backup};
use crate::clock::{Clock, SystemClock};

#[derive(Args)]
pub struct BackupArgs {
    /// Where the backup's folder is made
    dir: PathBuf,
    /// Also copy the master key; the backup alone then opens every account
    #[arg(long)]
    with_master_key: bool,
    /// Delete older backups there until this many are left, the new one included
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    keep: Option<u32>,
}

pub(super) fn run(args: BackupArgs) -> ExitCode {
    let options = Options {
        master_key: args.with_master_key,
        keep: args.keep,
    };
    let made = Setup::from_env()
        .map_err(anyhow::Error::from)
        .and_then(|setup| backup(&setup, &args.dir, options, SystemClock.now()));
    match made {
        Ok(made) => {
            report(&made, options);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("torii: no backup was made: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Only the folder goes to stdout, so it can be used in a script.
fn report(made: &Backup, options: Options) {
    println!("{}", made.dir.display());
    if options.master_key {
        eprintln!("the master key is in it, so it opens every account; keep it as safe as the key");
    } else {
        eprintln!(
            "the master key is not in it; without that key the secrets of the accounts cannot be \
             opened, so keep a copy of it elsewhere"
        );
    }
    if !made.config {
        eprintln!("warning: there is no config file, so none is in it");
    }
    if made.shared && options.keep.is_some() {
        eprintln!(
            "warning: no older backup was deleted, as others may write to the folder or to one \
             above it; `chmod go-w` on that one changes it"
        );
    }
    if !made.dropped.is_empty() {
        eprintln!("deleted older backups: {}", made.dropped.len());
    }
    if made.stuck > 0 {
        eprintln!(
            "warning: older backups that could not be deleted: {}",
            made.stuck
        );
    }
}
