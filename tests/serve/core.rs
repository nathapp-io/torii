//! A core dump would hold every secret that torii has open.

use super::common::{ANY_PORT, Served, TestDb, give_key, torii, torii_serve};

#[tokio::test]
async fn the_command_allows_itself_no_core_dumps() {
    let tmp = tempfile::TempDir::new().unwrap();
    let seen = tmp.path().join("seen");
    // What torii starts has the limits that torii has.
    let line = "{ ulimit -S -c; ulimit -H -c; } > \"$0\"";
    let command = serde_json::to_string(&["/bin/sh", "-c", line, seen.to_str().unwrap()]);
    let config = format!("{ANY_PORT}\n[alerts]\ncommand = {}\n", command.unwrap());
    std::fs::write(tmp.path().join("config.toml"), config).unwrap();
    let db = TestDb::new(tmp.path()).await;
    give_key(tmp.path());
    let _served = Served::start(torii_serve(tmp.path()).envs(db.envs()));

    let tested = torii(tmp.path()).args(["alerts", "test"]).output().unwrap();

    assert!(tested.status.success(), "{tested:?}");
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), "0\n0\n");
}
