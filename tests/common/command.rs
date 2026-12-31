//! Serving from a test's home on the database under test.

use std::path::Path;
use std::process::Command;

use torii::Setup;
use torii::paths::Home;
use torii::secret::MasterKey;

use super::TestDb;

/// The variables `torii serve` takes its database, master key and config file
/// from.
const VARIABLES: [&str; 6] = [
    "TORII_DATABASE_URL",
    "TORII_DATABASE_URL_FILE",
    "TORII_DATABASE_ALLOW_PLAINTEXT",
    "TORII_MASTER_KEY_FILE",
    "TORII_CONFIG_FILE",
    "TORII_LOG_FILE",
];

/// Puts a master key in `home`, as an operator must for PostgreSQL.
pub fn give_key(home: &Path) {
    MasterKey::load_or_create(&home.join("master.key")).unwrap();
}

/// What `serve` is given in this process.
pub fn setup(home: &Path, db: &TestDb) -> Setup {
    let home = Home {
        dir: home.to_path_buf(),
    };
    Setup {
        database: db.target(),
        ..Setup::at(home)
    }
}

/// `torii serve` from `home` on SQLite, whatever the tests' environment holds.
/// Add `TestDb::envs` to use the database under test.
pub fn torii_serve(home: &Path) -> Command {
    let mut command = torii(home);
    command.arg("serve");
    command
}

/// `torii` with `home`, whatever the tests' environment holds.
pub fn torii(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_torii"));
    command.env("TORII_HOME", home);
    // Those of the client library change how the test server is reached.
    for variable in VARIABLES.into_iter().chain(["PGHOSTADDR", "PGSSLROOTCERT"]) {
        command.env_remove(variable);
    }
    command
}
