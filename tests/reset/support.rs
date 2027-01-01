//! A home and database for one test, and the built `torii` run against them.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use torii::secret::MasterKey;
use torii::store::Store;

use super::common::{ANY_PORT, Cell, TestDb, torii};

/// What the gateway seals for its check value.
pub const CHECK: &[u8] = b"torii master key check";
pub const COPY_PREFIX: &str = "gateway.db.before-reset-";

pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Runs the binary with `home` as `TORII_HOME`. The user's home is set too, so
/// that nothing could reach a real one.
pub fn run(home: &Path, db: &TestDb, args: &[&str], stdin: &[u8]) -> Ran {
    run_with(home, db, args, stdin, &[])
}

/// `run` with more variables.
pub fn run_with(
    home: &Path,
    db: &TestDb,
    args: &[&str],
    stdin: &[u8],
    envs: &[(&str, &Path)],
) -> Ran {
    let mut command = torii(home);
    command.args(args).env("HOME", home).envs(db.envs());
    command.envs(envs.iter().copied());
    let output = assert_cmd::Command::from_std(command)
        .write_stdin(stdin)
        .timeout(Duration::from_secs(60))
        .output()
        .unwrap();
    Ran {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// The words of the table row that has `word` as one of its cells.
pub fn row(table: &str, word: &str) -> Vec<String> {
    let words = |line: &str| -> Vec<String> { line.split_whitespace().map(Into::into).collect() };
    table
        .lines()
        .map(words)
        .find(|cells| cells.iter().any(|cell| cell == word))
        .unwrap_or_else(|| panic!("no row with {word} in:\n{table}"))
}

/// A home with a config and no database content yet.
pub struct Fresh {
    pub home: tempfile::TempDir,
    pub db: TestDb,
    pub store: Store,
}

impl Fresh {
    pub async fn new() -> Fresh {
        let home = tempfile::TempDir::new().unwrap();
        std::fs::write(home.path().join("config.toml"), ANY_PORT).unwrap();
        let db = TestDb::new(home.path()).await;
        let store = db.store().await;
        Fresh { home, db, store }
    }

    pub fn path(&self) -> &Path {
        self.home.path()
    }

    pub fn key_path(&self) -> PathBuf {
        self.path().join("master.key")
    }

    /// Puts a key of its own in the home, in place of any there.
    pub fn new_key(&self) -> MasterKey {
        let key = MasterKey::generate();
        // Removed first: the file may be one torii made, for its owner only.
        let _ = std::fs::remove_file(self.key_path());
        MasterKey::load_or_create(&self.key_path()).unwrap();
        std::fs::write(self.key_path(), key.to_base64()).unwrap();
        key
    }

    pub async fn keep_check(&self, key: &MasterKey) {
        let sealed = key.seal(CHECK);
        self.store.keep_master_check(&sealed).await.unwrap();
    }

    pub async fn account(&self, provider: &str, name: &str, sealed: &[u8]) {
        self.db.add_account(provider, name, sealed).await;
    }

    pub async fn secret(&self, id: i64) -> Vec<u8> {
        self.store.account_secret(id).await.unwrap()
    }

    pub async fn check_opens_with(&self, key: &MasterKey) -> bool {
        let stored = self.store.master_check().await.unwrap().unwrap();
        key.open(&stored).is_ok_and(|plain| *plain == CHECK)
    }

    /// `torii master-key reset` with `args`.
    pub fn reset(&self, args: &[&str]) -> Ran {
        let args = [&["master-key", "reset"][..], args].concat();
        run(self.path(), &self.db, &args, b"")
    }

    /// Every row a reset may touch.
    pub async fn contents(&self) -> [Vec<Vec<Cell>>; 2] {
        [
            self.db.rows("SELECT * FROM meta ORDER BY name").await,
            self.db.rows("SELECT * FROM accounts ORDER BY id").await,
        ]
    }

    /// The copies a reset has left in the home.
    pub fn copies(&self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(self.path()).unwrap();
        let paths = entries.map(|entry| entry.unwrap().path());
        let is_copy = |path: &PathBuf| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with(COPY_PREFIX)
        };
        paths.filter(is_copy).collect()
    }

    /// No key, check value or secret is in what was printed.
    pub async fn assert_hidden(&self, ran: &Ran) {
        let mut hidden = vec!["sk-marker".to_string()];
        if let Ok(text) = std::fs::read_to_string(self.key_path()) {
            hidden.push(text.trim().to_string());
        }
        if let Some(check) = self.store.master_check().await.unwrap() {
            hidden.push(STANDARD.encode(check));
        }
        for hidden in hidden.iter().filter(|hidden| !hidden.is_empty()) {
            for text in [&ran.stdout, &ran.stderr] {
                assert!(!text.contains(hidden.as_str()), "{text}");
            }
        }
    }
}

/// A database set up with a key that has since been lost: the home holds
/// another. Accounts `one` and `two` have secrets and `bare` has none.
pub struct Lost {
    fresh: Fresh,
    pub old: MasterKey,
}

impl Lost {
    pub async fn new() -> Lost {
        let fresh = Fresh::new().await;
        let old = fresh.new_key();
        fresh.keep_check(&old).await;
        fresh.account("prov", "one", &old.seal(b"sk-marker")).await;
        fresh.account("other", "two", &old.seal(b"sk-marker")).await;
        fresh.account("prov", "bare", b"").await;
        fresh.new_key();
        Lost { fresh, old }
    }
}

impl Deref for Lost {
    type Target = Fresh;

    fn deref(&self) -> &Fresh {
        &self.fresh
    }
}
