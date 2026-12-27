//! A database with accounts and no check value, as one upgraded from before
//! there was one: a key that opens none of them must not become its key.

mod common;

use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::{TestDb, torii_serve};
use torii::secret::MasterKey;

/// `torii serve`, listening. Killed when dropped.
struct Served(Child);

impl Drop for Served {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

fn put_key(home: &Path, key: &MasterKey) {
    let path = home.join("master.key");
    std::fs::write(&path, format!("{}\n", key.to_base64())).unwrap();
    std::fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
}

async fn serve(home: &Path, db: &TestDb, address: &str) -> Served {
    let mut served = Served(
        torii_serve(home)
            .envs(db.envs())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{address}/healthz");
    let started = Instant::now();
    while client.get(&url).send().await.is_err() {
        let ended = served.0.try_wait().unwrap();
        assert!(ended.is_none(), "serve ended: {ended:?}");
        assert!(started.elapsed() < Duration::from_secs(60), "not listening");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    served
}

fn torii(home: &Path, args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_torii"))
        .args(args)
        .env("TORII_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin.as_bytes()).unwrap();
    drop(input);
    child.wait_with_output().unwrap()
}

fn add(home: &Path, name: &str) -> (bool, String) {
    let ran = torii(home, &["account", "add", "prov", name], "sk-new\n");
    let said = String::from_utf8(ran.stderr).unwrap();
    (ran.status.success(), said)
}

fn ok(home: &Path, args: &[&str]) -> String {
    let ran = torii(home, args, "");
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{args:?}: {said}");
    String::from_utf8(ran.stdout).unwrap()
}

#[tokio::test]
async fn a_key_that_opens_no_account_cannot_become_the_databases_key() {
    let home = tempfile::TempDir::new().unwrap();
    let home = home.path();
    let address = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    };
    let config =
        format!("listen = \"{address}\"\n[providers.prov]\nbase_url = \"https://example.test\"");
    std::fs::write(home.join("config.toml"), config).unwrap();
    let (right, wrong) = (MasterKey::generate(), MasterKey::generate());
    let db = TestDb::new(home).await;
    let store = db.store().await;
    let sealed = right.seal(b"sk-old");
    store.add_account("prov", "old", &sealed).await.unwrap();

    put_key(home, &wrong);
    let served = serve(home, &db, &address).await;
    let (added, said) = add(home, "new");

    assert!(!added, "it was added");
    assert!(said.contains("opens none of the stored accounts"), "{said}");
    assert!(said.contains("restore"), "{said}");
    assert!(!said.contains("sk-"), "{said}");
    assert_eq!(store.list_accounts(None).await.unwrap().len(), 1);
    assert_eq!(store.master_check().await.unwrap(), None);
    // Everything else goes on working.
    assert!(ok(home, &["account", "list"]).contains("unreadable"));
    ok(home, &["account", "disable", "1"]);
    ok(home, &["account", "enable", "1"]);
    ok(home, &["account", "order", "prov", "old"]);
    ok(home, &["key", "create", "caller"]);
    ok(home, &["status"]);
    ok(home, &["usage"]);
    drop(served);

    put_key(home, &right);
    let served = serve(home, &db, &address).await;
    let (added, said) = add(home, "new");

    assert!(added, "{said}");
    let check = store.master_check().await.unwrap().expect("a check value");
    assert!(right.open(&check).is_ok());
    drop(served);

    put_key(home, &wrong);
    let refused = torii_serve(home)
        .envs(db.envs())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert!(!refused.status.success());
    let said = String::from_utf8(refused.stderr).unwrap();
    assert!(said.contains("not the one this database"), "{said}");
}
