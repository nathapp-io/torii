//! What replacing a key, an account's secret and a lost master key leaves
//! behind: none of the old or new values in a log, a listing, an error, or the
//! database. The built `torii` is run, as an operator would.

use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use torii::secret::MasterKey;

use super::common::{ANY_PORT, FakeUpstream, Served, TestDb, torii, torii_serve};

const FIRST: &str = "sk-marker-first";
const SECOND: &str = "sk-marker-second";
const THIRD: &str = "sk-marker-third";
/// The label of the key: stored as it is, and so found where the values above
/// are looked for.
const LABEL: &str = "label-marker-caller";

struct Operator {
    home: tempfile::TempDir,
    db: TestDb,
    /// Everything that was printed or logged, and the body of each refused
    /// request, except the two replies that are there to give a key.
    said: String,
}

impl Operator {
    async fn new(upstream: &FakeUpstream) -> Operator {
        let home = tempfile::TempDir::new().unwrap();
        let address = upstream.addr;
        let config = format!("{ANY_PORT}\n[providers.prov]\nbase_url = \"http://{address}\"\n");
        std::fs::write(home.path().join("config.toml"), config).unwrap();
        let db = TestDb::new(home.path()).await;
        Operator {
            home,
            db,
            said: String::new(),
        }
    }

    fn path(&self) -> &Path {
        self.home.path()
    }

    fn serve(&self) -> Served {
        Served::start(torii_serve(self.path()).envs(self.db.envs()))
    }

    /// Ends `served` and keeps its log.
    fn stop(&mut self, mut served: Served) {
        self.said.push_str(&served.stop());
    }

    /// Runs `torii` and returns its status and stdout; stderr is kept.
    fn run(&mut self, args: &[&str], stdin: &str) -> (Option<i32>, String) {
        let mut command = torii(self.path());
        command.args(args).env("HOME", self.path());
        command.envs(self.db.envs());
        let output = assert_cmd::Command::from_std(command)
            .write_stdin(stdin.as_bytes())
            .timeout(Duration::from_secs(60))
            .output()
            .unwrap();
        self.said
            .push_str(&String::from_utf8(output.stderr).unwrap());
        let stdout = String::from_utf8(output.stdout).unwrap();
        (output.status.code(), stdout)
    }

    /// A command whose whole output is kept, and how it must end.
    fn told(&mut self, args: &[&str], stdin: &str, code: i32) {
        let (ended, stdout) = self.run(args, stdin);
        assert_eq!(ended, Some(code), "{args:?}: {}", self.said);
        self.said.push_str(&stdout);
    }

    /// The key that `key create` or `key replace` prints.
    fn key(&mut self, args: &[&str]) -> String {
        let (ended, stdout) = self.run(args, "");
        assert_eq!(ended, Some(0), "{args:?}: {}", self.said);
        stdout.trim_end().to_string()
    }

    /// A request with a key that is refused; what the reply says is kept.
    async fn refused(&mut self, served: &Served, key: &str) {
        let (status, body) = request(served, key).await;
        assert_eq!(status, 401, "{body}");
        assert!(body.contains("invalid gateway key"), "{body}");
        self.said.push_str(&body);
    }

    fn listings(&mut self) {
        for args in [
            &["account", "list"][..],
            &["key", "list"],
            &["project", "list"],
            &["status"],
            &["usage"],
            &["usage", "--by", "account"],
        ] {
            self.told(args, "", 0);
        }
    }

    /// A new master key in the home, in place of any there.
    fn new_master_key(&self) -> String {
        let text = MasterKey::generate().to_base64();
        let path = self.path().join("master.key");
        // Removed first: the file may be one torii made, for its owner only.
        let _ = std::fs::remove_file(&path);
        MasterKey::load_or_create(&path).unwrap();
        std::fs::write(&path, &text).unwrap();
        text
    }
}

/// The status and body of the reply to a request with `key`.
async fn request(served: &Served, key: &str) -> (u16, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/p/prov/v1/messages", served.address);
    let request = client.post(url).header("x-api-key", key).body("{}");
    let reply = request.send().await.unwrap();
    let status = reply.status().as_u16();
    (status, reply.text().await.unwrap())
}

fn holds(bytes: &[u8], wanted: &[u8]) -> bool {
    bytes.windows(wanted.len()).any(|window| window == wanted)
}

#[tokio::test]
async fn what_was_replaced_is_in_no_log_listing_error_or_database() {
    let upstream = FakeUpstream::start().await;
    let mut operator = Operator::new(&upstream).await;
    let old_master = operator.new_master_key();

    let served = operator.serve();
    let add = ["account", "add", "prov", "one"];
    operator.told(&add, &format!("{FIRST}\n"), 0);
    operator.told(&add, &format!("{FIRST}\n"), 1);
    operator.told(&["account", "replace", "1"], &format!("{SECOND}\n"), 0);
    operator.told(&["account", "replace", "9"], &format!("{SECOND}\n"), 1);
    // A secret and a key where they do not belong are not quoted back.
    operator.told(&["account", "replace", "1", SECOND], "", 2);
    let first = operator.key(&["key", "create", LABEL]);
    let second = operator.key(&["key", "replace", "1"]);
    operator.told(&["key", "replace", &second], "", 2);
    operator.told(&["key", "replace", "9"], "", 1);
    operator.refused(&served, &first).await;
    assert_eq!(request(&served, &second).await.0, 200);
    operator.listings();
    operator.stop(served);

    let new_master = operator.new_master_key();
    operator.told(&["master-key", "reset"], "", 2);
    operator.told(&["master-key", "reset", "--discard-secrets"], "", 0);
    let served = operator.serve();
    operator.listings();
    operator.told(&["account", "replace", "1"], &format!("{THIRD}\n"), 0);
    assert_eq!(request(&served, &second).await.0, 200);
    operator.listings();
    operator.stop(served);

    // All of it happened, so the absences below mean something.
    let seen = upstream.seen();
    let sent: Vec<String> = seen
        .iter()
        .map(|s| s.values("x-api-key").join(","))
        .collect();
    assert_eq!(sent, [SECOND, THIRD]);
    for line in ["key replaced", "secret replaced", "discarded 1 secret"] {
        assert!(operator.said.contains(line), "{line}: {}", operator.said);
    }

    let mut hidden: Vec<Vec<u8>> = [FIRST, SECOND, THIRD, &first, &second]
        .map(|value| value.as_bytes().to_vec())
        .to_vec();
    for master in [&old_master, &new_master] {
        hidden.push(master.as_bytes().to_vec());
        hidden.push(STANDARD.decode(master).unwrap());
    }
    let mut kept = operator.db.every_text_and_blob().await;
    // The scan reads what is stored: the key's label is found.
    let found = |kept: &[Vec<u8>]| kept.iter().any(|bytes| holds(bytes, LABEL.as_bytes()));
    assert!(found(&kept), "the scan of the tables finds nothing");
    let in_the_tables = kept.len();
    // On SQLite also the files themselves, the copy the reset made among them.
    for entry in std::fs::read_dir(operator.path()).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if name.starts_with("gateway.db") {
            kept.push(std::fs::read(entry.path()).unwrap());
        }
    }
    if !operator.db.is_postgres() {
        let files = &kept[in_the_tables..];
        assert!(found(files), "the scan of the files finds nothing");
    }
    for (index, value) in hidden.iter().enumerate() {
        // Named by its place: the value itself is not to be printed.
        assert!(
            !holds(operator.said.as_bytes(), value),
            "value {index} was said"
        );
        let stored = kept.iter().any(|bytes| holds(bytes, value));
        assert!(!stored, "value {index} is stored");
    }
}
