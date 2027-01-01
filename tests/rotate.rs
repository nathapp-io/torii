//! `torii master-key rotate`: a new key, and every account works as before.

mod common;
#[path = "rotate/cut_off.rs"]
mod cut_off;
#[path = "rotate/named.rs"]
mod named;
#[path = "rotate/refusals.rs"]
mod refusals;
#[path = "reset/support.rs"]
#[allow(dead_code)] // shared with the tests of the reset
mod support;
#[path = "rotate/tied.rs"]
mod tied;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::{ANY_PORT, FakeUpstream, Served, torii_serve};
use support::{Fresh, Ran, run};
use torii::sealer::Sealer;
use torii::secret::MasterKey;

/// A home whose provider is at an upstream, with two accounts and a key.
pub struct Set {
    pub fresh: Fresh,
    pub upstream: FakeUpstream,
    pub old: MasterKey,
    pub key: String,
}

impl Set {
    pub async fn up() -> Set {
        let upstream = FakeUpstream::start().await;
        let fresh = Fresh::new().await;
        let config = format!(
            "{ANY_PORT}\n[providers.prov]\nbase_url = \"http://{}\"\n",
            upstream.addr
        );
        std::fs::write(fresh.path().join("config.toml"), config).unwrap();
        let old = fresh.new_key();
        let mut set = Set {
            fresh,
            upstream,
            old,
            key: String::new(),
        };
        let _served = set.serve();
        set.done(&["account", "add", "prov", "one"], b"sk-marker-one\n");
        set.done(&["account", "add", "prov", "two"], b"sk-marker-two\n");
        let made = set.done(&["key", "create", "caller"], b"");
        set.key = made.stdout.trim_end().to_string();
        set
    }

    pub fn serve(&self) -> Served {
        Served::start(torii_serve(self.fresh.path()).envs(self.fresh.db.envs()))
    }

    pub fn run(&self, args: &[&str], stdin: &[u8]) -> Ran {
        run(self.fresh.path(), &self.fresh.db, args, stdin)
    }

    pub fn done(&self, args: &[&str], stdin: &[u8]) -> Ran {
        let ran = self.run(args, stdin);
        assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
        ran
    }

    pub fn rotate(&self) -> Ran {
        self.run(&["master-key", "rotate"], b"")
    }

    /// Sends a request and returns the secret that the provider was given.
    pub async fn secret_sent(&self, served: &Served) -> String {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{}/p/prov/v1/messages", served.address);
        let request = client.post(url).header("x-api-key", &self.key).body("{}");
        assert_eq!(request.send().await.unwrap().status(), 200);
        let seen = self.upstream.seen();
        seen.last().unwrap().values("x-api-key").join(",")
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.fresh.path().join(name)
    }

    /// The files in the home that start with `prefix`.
    pub fn files(&self, prefix: &str) -> Vec<PathBuf> {
        files(self.fresh.path(), prefix)
    }

    pub async fn sealer(&self, key: &Path) -> Option<Sealer> {
        let check = self.fresh.store.master_check().await.unwrap().unwrap();
        Sealer::of_database(MasterKey::load(key).unwrap(), &check).ok()
    }
}

fn files(home: &Path, prefix: &str) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(home).unwrap();
    let mut paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    paths.retain(|path| {
        let name = path.file_name().unwrap().to_string_lossy();
        name.starts_with(prefix)
    });
    paths
}

const KEPT: &str = "master.key.before-rotate-";
const COPY: &str = "gateway.db.before-rotate-";

#[tokio::test]
async fn every_account_works_with_the_new_key() {
    let set = Set::up().await;
    let disabled = "account disable 2".split(' ').collect::<Vec<_>>();
    let mut served = set.serve();
    set.done(&disabled, b"");
    let accounts = set.done(&["account", "list"], b"").stdout;
    served.stop();

    let ran = set.rotate();

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("sealed 2 secrets anew"),
        "{}",
        ran.stderr
    );
    set.fresh.assert_hidden(&ran).await;
    let new = set.fresh.key_path();
    let mode = std::fs::metadata(&new).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(set.sealer(&new).await.unwrap().is_tied());
    let served = set.serve();
    assert_eq!(set.secret_sent(&served).await, "sk-marker-one");
    assert_eq!(set.done(&["account", "list"], b"").stdout, accounts);
    // The one that was disabled has kept its secret too.
    set.done(&["account", "enable", "2"], b"");
    set.done(&["account", "disable", "1"], b"");
    assert_eq!(set.secret_sent(&served).await, "sk-marker-two");
}

#[tokio::test]
async fn what_was_before_is_kept_and_named() {
    let set = Set::up().await;

    let ran = set.rotate();

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let kept = set.files(KEPT);
    assert_eq!(kept.len(), 1);
    let old = MasterKey::load(&kept[0]).unwrap();
    assert_eq!(old.to_base64(), set.old.to_base64());
    assert!(set.files("master.key.new").is_empty());
    let copies = set.files(COPY);
    assert_eq!(copies.len(), usize::from(!set.fresh.db.is_postgres()));
    for path in kept.iter().chain(&copies) {
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(
            ran.stderr.contains(path.to_str().unwrap()),
            "{}",
            ran.stderr
        );
    }
}

/// So that what a rotation leaves can be rotated.
#[tokio::test]
async fn it_can_be_done_again() {
    let set = Set::up().await;

    assert_eq!(set.rotate().code, Some(0));
    let between = std::fs::read(set.fresh.key_path()).unwrap();
    let again = set.rotate();

    assert_eq!(again.code, Some(0), "{}", again.stderr);
    assert_ne!(std::fs::read(set.fresh.key_path()).unwrap(), between);
    assert_eq!(set.files(KEPT).len(), 2);
    let served = set.serve();
    assert_eq!(set.secret_sent(&served).await, "sk-marker-one");
}

/// The README's way back: the copy, and the key that was kept for it.
#[tokio::test]
async fn the_copy_from_before_opens_with_the_kept_key() {
    let set = Set::up().await;
    if set.fresh.db.is_postgres() {
        return;
    }
    assert_eq!(set.rotate().code, Some(0));
    for name in ["gateway.db", "gateway.db-wal", "gateway.db-shm"] {
        let _ = std::fs::remove_file(set.file(name));
    }
    std::fs::rename(&set.files(COPY)[0], set.file("gateway.db")).unwrap();

    let refused = set.run(&["serve"], b"");

    let kept = set.files(KEPT).remove(0);
    let hint = format!("the right one is in {}", kept.display());
    assert!(refused.stderr.contains(&hint), "{}", refused.stderr);
    std::fs::rename(&kept, set.fresh.key_path()).unwrap();
    let served = set.serve();
    assert_eq!(set.secret_sent(&served).await, "sk-marker-one");
}
