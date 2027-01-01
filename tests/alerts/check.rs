//! `torii alerts check`, as a process beside a torii.

use std::path::Path;
use std::process::Output;

use super::common::{ANY_PORT, Served, TestDb, give_key, torii, torii_serve};

fn check(home: &Path) -> Output {
    let mut command = torii(home);
    // It is to work also when this is wrong, which keeps torii from starting.
    command.env("TORII_DATABASE_URL_FILE", "/zz-gone");
    command.args(["alerts", "check", "--backups"]).arg(home);
    command.output().unwrap()
}

#[tokio::test]
async fn it_finds_the_torii_of_its_home() {
    let home = tempfile::TempDir::new().unwrap();
    give_key(home.path());
    let db = TestDb::new(home.path()).await;
    let config = home.path().join("config.toml");
    std::fs::write(&config, ANY_PORT).unwrap();
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    // The port it was given, as only a config with a port can be asked.
    let address = &served.address;
    let alerts = format!("listen = \"{address}\"\n[alerts]\ncommand = [\"/bin/cat\"]\n");
    std::fs::write(&config, alerts).unwrap();

    let found = check(home.path());
    served.stop();
    std::fs::write(&config, "").unwrap();
    let without = check(home.path());

    let said = String::from_utf8_lossy(&found.stdout);
    assert_eq!(said, "torii answers\nThere is no backup in the folder.\n");
    assert!(
        found.status.success() && found.stderr.is_empty(),
        "{found:?}"
    );
    assert_eq!(without.status.code(), Some(1));
    let said = String::from_utf8_lossy(&without.stderr);
    assert!(said.contains("no command for alerts"), "{said}");
}
