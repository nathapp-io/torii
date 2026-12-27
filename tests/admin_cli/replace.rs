//! `torii account replace`, and an account that has no secret.

use std::path::Path;
use std::time::Duration;

use torii::secret::MasterKey;

use super::common::{ANY_PORT, Canned, FakeUpstream, Served, TestDb, give_key, torii_serve};
use super::support::*;

/// `account replace` with `stdin`.
async fn replace(home: &Path, id: &str, stdin: &[u8]) -> Ran {
    run_in(home, &["account", "replace", id], stdin).await
}

#[tokio::test]
async fn a_replaced_secret_is_used_at_the_next_request() {
    let (upstream, gateway) = setup().await;
    let home = gateway.home.path();
    let key = gateway.key("caller").await;
    add_account(&gateway, "prov", "one", "sk-old").await;
    add_account(&gateway, "prov", "two", "sk-two").await;
    answer(&upstream, 200, WITH_USAGE);
    proxy(&gateway, &key, "prov").await;
    // `one` rests, and is disabled besides.
    answer(&upstream, 429, "");
    proxy(&gateway, &key, "prov").await;
    ok(&gateway, &["account", "disable", "1"]).await;
    let used = ok(&gateway, &["usage", "--by", "account"]).await.stdout;
    let before = gateway.store.list_accounts(None).await.unwrap();

    let ran = replace(home, "1", b"sk-new\r\n").await;

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert_eq!(ran.stderr, "replaced the secret of account 1\n");
    let after = gateway.store.list_accounts(None).await.unwrap();
    let mut wanted = before;
    wanted[0].enabled = true;
    wanted[0].disabled_reason = None;
    assert_eq!(after, wanted);
    let list = ok(&gateway, &["account", "list"]).await.stdout;
    assert_eq!(row(&list, "one")[..4], ["1", "prov", "one", "active"]);
    assert_eq!(
        ok(&gateway, &["usage", "--by", "account"]).await.stdout,
        used
    );
    assert_eq!(proxy(&gateway, &key, "prov").await, 200);
    assert_eq!(secrets(&upstream), ["sk-old", "sk-old", "sk-two", "sk-new"]);
    let missing = replace(home, "99", b"sk-new\n").await;
    assert_eq!(missing.code, Some(1));
    assert!(
        missing.stderr.contains("no such account"),
        "{}",
        missing.stderr
    );
    let (status, _) = admin(&gateway, "PUT", "/accounts/99/secret", r#"{"secret":"x"}"#).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn replacing_checks_the_secret_like_adding() {
    let (upstream, gateway) = setup().await;
    let home = gateway.home.path();
    let key = gateway.key("caller").await;
    add_account(&gateway, "prov", "one", "sk-old").await;
    let stored = gateway.store.account_secret(1).await.unwrap();
    let cases: [(&[u8], &str); 6] = [
        (b"\n", "empty"),
        (b"", "empty"),
        (b"sk-\x01marker\n", "header"),
        (b" sk-marker\n", "header"),
        (b"sk-marker \n", "header"),
        (b"sk-\xffmarker\n", "header"),
    ];

    for (stdin, expected) in cases {
        let ran = replace(home, "1", stdin).await;

        assert_eq!(ran.code, Some(1), "{stdin:?}");
        assert!(ran.stderr.contains(expected), "{}", ran.stderr);
        assert!(!ran.stderr.contains("marker"), "{}", ran.stderr);
    }
    for extra in [
        &["1", "sk-marker"][..],
        &["sk-marker"],
        &["1", "--secret=sk-marker"],
        &["1", "-sk-marker"],
        &[],
    ] {
        let args = [&["account", "replace"][..], extra].concat();

        let ran = run_in(home, &args, b"").await;

        assert_eq!(ran.code, Some(2), "{extra:?}");
        assert!(ran.stderr.contains("stdin"), "{}", ran.stderr);
        assert!(
            ran.stderr.contains("account replace <id>"),
            "{}",
            ran.stderr
        );
        assert!(!ran.stderr.contains("marker"), "{}", ran.stderr);
    }
    assert_eq!(gateway.store.account_secret(1).await.unwrap(), stored);
    assert_eq!(proxy(&gateway, &key, "prov").await, 200);
    assert_eq!(secrets(&upstream), ["sk-old"]);
}

/// Waits until the upstream has been sent `count` requests.
async fn until_sent(upstream: &FakeUpstream, count: usize) {
    let sent = async {
        while upstream.seen().len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(30), sent).await;
    waited.expect("nothing was sent");
}

/// What a request under way learns is about what it was sent with, not about
/// the account as the operator has left it since.
#[tokio::test]
async fn a_reply_to_a_request_sent_before_a_change_does_not_rest_the_account() {
    let changes: [(&[&str], &[u8]); 2] = [
        (&["account", "replace", "1"], b"sk-new\n"),
        (&["account", "enable", "1"], b""),
    ];
    for (args, stdin) in changes {
        // A 401 counts only once another account has served the request.
        for status in [429, 500, 401] {
            let (upstream, gateway) = setup().await;
            let key = gateway.key("caller").await;
            add_account(&gateway, "prov", "one", "sk-old").await;
            add_account(&gateway, "prov", "two", "sk-two").await;
            let release = upstream.enqueue_held(Canned::new(status, &[], vec![]));
            answer(&upstream, 200, WITH_USAGE);
            let change = async {
                until_sent(&upstream, 1).await;
                let ran = run_in(gateway.home.path(), args, stdin).await;
                assert_eq!(ran.code, Some(0), "{}", ran.stderr);
                release.send(()).unwrap();
            };

            let (served, ()) = tokio::join!(proxy(&gateway, &key, "prov"), change);

            assert_eq!(served, 200);
            assert_eq!(gateway.pool.cooling_until(1), None, "{args:?} {status}");
        }
    }
}

/// A home whose config has `prov` at `upstream`, with a master key.
fn home_with(upstream: &FakeUpstream) -> (tempfile::TempDir, MasterKey) {
    let home = tempfile::TempDir::new().unwrap();
    let address = upstream.addr;
    let config = format!("{ANY_PORT}\n[providers.prov]\nbase_url = \"http://{address}\"\n");
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    give_key(home.path());
    let key = MasterKey::load(&home.path().join("master.key")).unwrap();
    (home, key)
}

async fn done(home: &Path, args: &[&str], stdin: &[u8]) -> Ran {
    let ran = run_in(home, args, stdin).await;
    assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
    ran
}

async fn request(served: &Served, key: &str) -> u16 {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/p/prov/v1/messages", served.address);
    let request = client.post(url).header("x-api-key", key).body("{}");
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn an_account_without_a_secret_says_so() {
    let upstream = FakeUpstream::start().await;
    let (home, master) = home_with(&upstream);
    let home = home.path();
    let db = TestDb::new(home).await;
    let store = db.store().await;
    db.add_account("prov", "bare", b"").await;
    let off = db.add_account("prov", "off", b"").await;
    store
        .set_account_enabled(off, false, Some("wiped"))
        .await
        .unwrap();
    let sealed = master.seal(b"sk-good");
    db.add_account("prov", "good", &sealed).await;

    let mut served = Served::start(torii_serve(home).envs(db.envs()));
    let list = done(home, &["account", "list"], b"").await.stdout;
    let off = run_in(home, &["account", "enable", "2"], b"").await;
    let bare = run_in(home, &["account", "enable", "1"], b"").await;
    let key = done(home, &["key", "create", "caller"], b"").await.stdout;
    assert_eq!(request(&served, key.trim_end()).await, 200);

    let cells = row(&list, "bare");
    assert_eq!(
        cells[3..],
        ["disabled", "-", "the", "account", "has", "no", "secret"]
    );
    assert_eq!(row(&list, "off")[3..], ["disabled", "-", "wiped"]);
    for ran in [off, bare] {
        assert_eq!(ran.code, Some(1));
        let said = "the account has no secret; give it one with `torii account replace`";
        assert!(ran.stderr.contains(said), "{}", ran.stderr);
    }
    assert!(!store.list_accounts(None).await.unwrap()[1].enabled);
    assert_eq!(secrets(&upstream), ["sk-good"]);
    done(home, &["account", "replace", "2"], b"sk-again\n").await;
    let list = done(home, &["account", "list"], b"").await.stdout;
    assert_eq!(row(&list, "off")[3], "active");
    let log = served.stop();
    assert!(!log.contains("could not be opened"), "{log}");
    assert!(!log.contains("ERROR"), "{log}");
}

/// No secret is open in an empty one, so it says nothing about the key: a
/// database that holds only such accounts takes the key at hand.
#[tokio::test]
async fn accounts_without_a_secret_do_not_keep_the_key_unknown() {
    let upstream = FakeUpstream::start().await;
    let (home, _) = home_with(&upstream);
    let home = home.path();
    let db = TestDb::new(home).await;
    let store = db.store().await;
    db.add_account("prov", "bare", b"").await;

    let _served = Served::start(torii_serve(home).envs(db.envs()));
    done(home, &["account", "replace", "1"], b"sk-new\n").await;

    assert!(store.master_check().await.unwrap().is_some());
}

#[tokio::test]
async fn no_secret_is_shown() {
    let upstream = FakeUpstream::start().await;
    let (home, master) = home_with(&upstream);
    let home = home.path();
    let db = TestDb::new(home).await;
    let mut served = Served::start(torii_serve(home).envs(db.envs()));

    let args = ["account", "add", "prov", "one"];
    let added = done(home, &args, b"sk-marker-old\n").await;
    let replaced = done(home, &["account", "replace", "1"], b"sk-marker-new\n").await;
    let missing = replace(home, "99", b"sk-marker-lost\n").await;
    let list = done(home, &["account", "list"], b"").await;
    let status = done(home, &["status"], b"").await;
    let key = done(home, &["key", "create", "caller"], b"").await.stdout;
    assert_eq!(request(&served, key.trim_end()).await, 200);

    assert_eq!(secrets(&upstream), ["sk-marker-new"]);
    let log = served.stop();
    assert_eq!(log.matches("account secret replaced").count(), 1, "{log}");
    let line = log
        .lines()
        .find(|line| line.contains("account secret replaced"))
        .unwrap();
    assert!(
        line.ends_with(": account secret replaced account_id=1 by=\"cli\""),
        "{line}"
    );
    let check = db.store().await.master_check().await.unwrap().unwrap();
    let hidden = ["sk-marker".to_string(), master.to_base64(), base64(&check)];
    for ran in [added, replaced, missing, list, status] {
        for hidden in &hidden {
            assert!(!ran.stdout.contains(hidden), "{}", ran.stdout);
            assert!(!ran.stderr.contains(hidden), "{}", ran.stderr);
        }
    }
    for hidden in &hidden {
        assert!(!log.contains(hidden), "{log}");
    }
    for value in db.every_text_and_blob().await {
        assert!(!value.windows(9).any(|part| part == b"sk-marker"));
    }
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
