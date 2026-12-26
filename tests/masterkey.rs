//! A missing or wrong master key must not look healthy.

mod common;

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

use common::TestGateway;
use torii::paths::Home;
use torii::secret::MasterKey;
use torii::serve;
use torii::store::Store;

#[tokio::test]
async fn serve_refuses_a_missing_master_key_when_accounts_exist() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = Home {
        dir: tmp.path().to_path_buf(),
    };
    std::fs::write(home.config(), "listen = \"127.0.0.1:0\"").unwrap();
    let store = Store::open(&home.db()).unwrap();
    store.add_account("prov", "one", b"sealed").unwrap();
    let path = home.master_key();

    let served = tokio::time::timeout(Duration::from_secs(5), serve(home, async {})).await;

    let error = served.unwrap().unwrap_err();
    let expected = format!(
        "master key is missing but accounts exist; restore {} or remove the accounts",
        path.display()
    );
    assert_eq!(format!("{error:#}"), expected);
    assert!(!path.exists());
}

#[tokio::test]
async fn serve_warns_once_with_the_number_of_unopenable_secrets() {
    let tmp = tempfile::TempDir::new().unwrap();
    let address = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    };
    std::fs::write(
        tmp.path().join("config.toml"),
        format!("listen = \"{address}\""),
    )
    .unwrap();
    let master = MasterKey::load_or_create(&tmp.path().join("master.key")).unwrap();
    let store = Store::open(&tmp.path().join("gateway.db")).unwrap();
    store
        .add_account("prov", "zz-good", &master.seal(b"sk-marker"))
        .unwrap();
    store.add_account("prov", "zz-bad-one", b"damaged").unwrap();
    store.add_account("prov", "zz-bad-two", b"damaged").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_torii"))
        .arg("serve")
        .env("TORII_HOME", tmp.path())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for _ in 0..500 {
        let url = format!("http://{address}/healthz");
        if client.get(&url).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    child.kill().unwrap();
    let mut log = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();
    child.wait().unwrap();

    let warnings: Vec<_> = log
        .lines()
        .filter(|line| line.contains("WARN") && line.contains("stored secret"))
        .collect();
    assert_eq!(warnings.len(), 1, "{log}");
    assert!(warnings[0].contains("count=2"), "{log}");
    assert!(!log.contains("zz-") && !log.contains("sk-marker"), "{log}");
}

#[tokio::test]
async fn account_list_and_status_show_an_unreadable_account() {
    let gateway = TestGateway::start("[providers.prov]\nbase_url = \"https://example.test\"").await;
    gateway.account("prov", "good", "sk-marker");
    gateway
        .store
        .add_account("prov", "bad", b"damaged")
        .unwrap();

    for command in [&["account", "list"][..], &["status"][..]] {
        let home = gateway.home.path().to_path_buf();
        // Off the runtime's thread, so the gateway in this process can answer.
        let output = tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_torii"))
                .args(command)
                .env("TORII_HOME", home)
                .output()
                .unwrap()
        })
        .await
        .unwrap();

        let text = String::from_utf8(output.stdout).unwrap();
        let line = |name: &str| {
            text.lines()
                .find(|line| line.split_whitespace().nth(2) == Some(name))
                .unwrap()
        };
        assert!(line("good").contains("active"), "{text}");
        assert!(line("bad").contains("unreadable"), "{text}");
        assert!(
            line("bad").contains("stored secret could not be opened"),
            "{text}"
        );
    }
}
