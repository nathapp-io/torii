//! `torii master-key`. It runs on its own: no gateway, home or file.

use clap::Subcommand;

use crate::secret::MasterKey;

#[derive(Subcommand)]
pub enum MasterKeyCommand {
    /// Print a new master key; nothing is stored
    New,
}

pub(super) fn run(command: MasterKeyCommand) {
    match command {
        MasterKeyCommand::New => {
            // Only the key goes to stdout, so it can be piped.
            println!("{}", MasterKey::generate().to_base64());
            eprintln!("keep it safe; every instance of one database needs this same key");
        }
    }
}
