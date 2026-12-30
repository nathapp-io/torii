//! What a reset leaves behind, and what it keeps a copy of.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use torii::secret::MasterKey;

use super::common::{ANY_PORT, FakeUpstream, Served, torii_serve};
use super::support::*;

/// A home whose providers are at `upstream`, set up with a key of its own.
async fn set_up(upstream: &FakeUpstream) -> (Fresh, MasterKey) {
    let fresh = Fresh::new().await;
    write_config(fresh.path(), upstream);
    let key = fresh.new_key();
    (fresh, key)
}

fn write_config(home: &Path, upstream: &FakeUpstream) {
    let address = upstream.addr;
    let config = format!(
        "{ANY_PORT}\n[providers.prov]\nbase_url = \"http://{address}\"\n\
         [providers.other]\nbase_url = \"http://{address}\"\n"
    );
    std::fs::write(home.join("config.toml"), config).unwrap();
}

/// A command to the running gateway, which must succeed.
fn done(fresh: &Fresh, args: &[&str], stdin: &[u8]) -> Ran {
    let ran = run(fresh.path(), &fresh.db, args, stdin);
    assert_eq!(ran.code, Some(0), "{args:?}: {}", ran.stderr);
    ran
}

async fn request(served: &Served, key: &str) -> u16 {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/p/prov/v1/messages", served.address);
    let request = client.post(url).header("x-api-key", key).body("{}");
    request.send().await.unwrap().status().as_u16()
}

fn sent(upstream: &FakeUpstream) -> Vec<String> {
    let seen = upstream.seen();
    seen.iter()
        .map(|seen| seen.values("x-api-key").join(","))
        .collect()
}

const LISTINGS: [&[&str]; 4] = [
    &["key", "list"],
    &["project", "list"],
    &["usage", "--by", "account"],
    &["usage"],
];

#[tokio::test]
async fn reset_omits_deleted_account_and_preserves_its_reason() {
    let fresh = Fresh::new().await;
    let old = fresh.new_key();
    fresh.keep_check(&old).await;
    fresh
        .account("prov", "one", &old.seal(b"sk-marker-one"))
        .await;
    let deleted = fresh.store.list_accounts(None).await.unwrap().remove(0);
    fresh.store.delete_account(deleted.id).await.unwrap();
    let new = fresh.new_key();

    let ran = fresh.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(!ran.stdout.contains("one"), "{}", ran.stdout);
    let sql = format!(
        "SELECT disabled_reason FROM accounts WHERE id = {}",
        deleted.id
    );
    let rows = fresh.db.rows(&sql).await;
    assert_eq!(rows[0][0].text().as_deref(), Some("deleted by operator"));
    assert_eq!(fresh.secret(deleted.id).await, Vec::<u8>::new());
    assert!(fresh.check_opens_with(&new).await);
}

#[tokio::test]
async fn after_a_reset_everything_but_the_secrets_is_there() {
    let upstream = FakeUpstream::start().await;
    let (fresh, _) = set_up(&upstream).await;
    let mut served = Served::start(torii_serve(fresh.path()).envs(fresh.db.envs()));
    done(
        &fresh,
        &["account", "add", "prov", "one"],
        b"sk-marker-one\n",
    );
    done(
        &fresh,
        &["account", "add", "prov", "two"],
        b"sk-marker-two\n",
    );
    done(
        &fresh,
        &["account", "add", "other", "far"],
        b"sk-marker-far\n",
    );
    done(&fresh, &["account", "order", "prov", "two", "one"], b"");
    done(
        &fresh,
        &["project", "create", "team", "--limit", "day:requests=50"],
        b"",
    );
    let args = [
        "key",
        "create",
        "caller",
        "--project",
        "team",
        "--limit",
        "day:requests=9",
    ];
    let key = done(&fresh, &args, b"").stdout.trim_end().to_string();
    assert_eq!(request(&served, &key).await, 200);
    let shown = LISTINGS.map(|args| done(&fresh, args, b"").stdout);
    served.stop();
    let accounts = fresh.store.list_accounts(None).await.unwrap();
    let new = fresh.new_key();

    let ran = fresh.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.stderr.contains("discarded 3 secrets"), "{}", ran.stderr);
    let copies = fresh.copies();
    assert_eq!(copies.len(), usize::from(!fresh.db.is_postgres()));
    for copy in &copies {
        assert!(
            ran.stderr.contains(copy.to_str().unwrap()),
            "{}",
            ran.stderr
        );
    }
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines,
        [
            "torii account replace 3  # other far",
            "torii account replace 2  # prov two",
            "torii account replace 1  # prov one",
        ]
    );
    fresh.assert_hidden(&ran).await;
    assert!(fresh.check_opens_with(&new).await);
    let mut wanted = accounts;
    for account in &mut wanted {
        account.enabled = false;
        account.disabled_reason = Some("secret discarded by a master key reset".into());
        let secret = fresh.store.account_secret(account.id).await.unwrap();
        assert!(secret.is_empty(), "{}", account.id);
    }
    assert_eq!(fresh.store.list_accounts(None).await.unwrap(), wanted);

    let served = Served::start(torii_serve(fresh.path()).envs(fresh.db.envs()));
    assert_eq!(LISTINGS.map(|args| done(&fresh, args, b"").stdout), shown);
    let list = done(&fresh, &["account", "list"], b"").stdout;
    assert_eq!(row(&list, "one")[3], "disabled");
    assert!(
        list.contains("secret discarded by a master key reset"),
        "{list}"
    );
    for id in ["1", "2", "3"] {
        done(
            &fresh,
            &["account", "replace", id],
            format!("sk-new-{id}\n").as_bytes(),
        );
    }
    assert_eq!(request(&served, &key).await, 200);
    // The order that was set: `two` is still tried first.
    assert_eq!(sent(&upstream), ["sk-marker-two", "sk-new-2"]);
}

#[tokio::test]
async fn the_copy_opens_with_the_old_key() {
    let upstream = FakeUpstream::start().await;
    let (fresh, old) = set_up(&upstream).await;
    if fresh.db.is_postgres() {
        return;
    }
    fresh.keep_check(&old).await;
    fresh.account("prov", "one", &old.seal(b"sk-marker")).await;
    let key = fresh.store.create_key("caller", None).await.unwrap().1;
    let old_key_file = std::fs::read(fresh.key_path()).unwrap();
    // The store stays open, so what it wrote is still in the log beside the
    // database file.
    let log = std::fs::metadata(fresh.path().join("gateway.db-wal")).unwrap();
    assert!(log.len() > 0);
    fresh.new_key();

    let ran = fresh.reset(&["--discard-secrets"]);

    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    let [copy] = &fresh.copies()[..] else {
        panic!("copies: {:?}", fresh.copies());
    };
    let name = copy.file_name().unwrap().to_str().unwrap();
    let seconds = name.strip_prefix(COPY_PREFIX).unwrap();
    assert!(seconds.parse::<u64>().is_ok(), "{name}");
    let mode = std::fs::metadata(copy).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let back = tempfile::TempDir::new().unwrap();
    write_config(back.path(), &upstream);
    std::fs::copy(copy, back.path().join("gateway.db")).unwrap();
    std::fs::write(back.path().join("master.key"), old_key_file).unwrap();
    std::fs::set_permissions(
        back.path().join("master.key"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let served = Served::start(&mut torii_serve(back.path()));

    assert_eq!(request(&served, &key).await, 200);
    assert_eq!(sent(&upstream), ["sk-marker"]);
}

/// Instances on other machines are not stopped by the command: one that still
/// runs with the old key stores nothing afterwards.
#[tokio::test]
async fn a_running_instance_cannot_undo_a_reset() {
    let upstream = FakeUpstream::start().await;
    let (fresh, _) = set_up(&upstream).await;
    if !fresh.db.is_postgres() {
        return;
    }
    let _running = Served::start(torii_serve(fresh.path()).envs(fresh.db.envs()));
    done(&fresh, &["account", "add", "prov", "one"], b"sk-marker\n");
    let elsewhere = tempfile::TempDir::new().unwrap();
    let new = MasterKey::generate();
    let path = elsewhere.path().join("master.key");
    MasterKey::load_or_create(&path).unwrap();
    std::fs::write(&path, new.to_base64()).unwrap();

    let args = ["master-key", "reset", "--discard-secrets"];
    let reset = run(elsewhere.path(), &fresh.db, &args, b"");
    let added = run(
        fresh.path(),
        &fresh.db,
        &["account", "add", "prov", "two"],
        b"sk-marker\n",
    );
    let replaced = run(
        fresh.path(),
        &fresh.db,
        &["account", "replace", "1"],
        b"sk-marker\n",
    );

    assert_eq!(reset.code, Some(0), "{}", reset.stderr);
    for ran in [added, replaced] {
        assert_eq!(ran.code, Some(1), "{}", ran.stderr);
        let said = "the master key of this database was changed";
        assert!(ran.stderr.contains(said), "{}", ran.stderr);
    }
    let accounts = fresh.store.list_accounts(None).await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert!(fresh.store.account_secret(1).await.unwrap().is_empty());
    assert!(fresh.check_opens_with(&new).await);
}
