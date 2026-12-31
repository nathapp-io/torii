//! A key's or a project's own cap on requests under way.

use serde_json::Value;
use tokio::sync::oneshot;

use super::common::{Canned, FakeUpstream, TestGateway};
use super::support::*;

/// A gateway whose config caps each key at `per_key`, with the keys 1, `a`, in
/// the project `app`, and 2, `b`, in `default`.
async fn capped(per_key: u32) -> (FakeUpstream, TestGateway, [String; 2]) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[load]\nparallel_per_key = {per_key}\n[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    ok(&gateway, &["project", "create", "app"]).await;
    let a = ok(&gateway, &["key", "create", "a", "--project", "app"]).await;
    let b = ok(&gateway, &["key", "create", "b"]).await;
    let keys = [a, b].map(|made| made.stdout.trim().to_string());
    (upstream, gateway, keys)
}

/// Requests of `key` that stay under way until the senders are dropped.
async fn hold(
    upstream: &FakeUpstream,
    gateway: &TestGateway,
    key: &str,
    count: usize,
) -> Vec<oneshot::Sender<()>> {
    let mut held = Vec::new();
    for _ in 0..count {
        let before = upstream.seen().len();
        held.push(upstream.enqueue_held(Canned::new(200, &[], vec![])));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = client.post(gateway.url("/p/prov/v1/messages")).body("{}");
        tokio::spawn(request.header("x-api-key", key).send());
        let sent = async {
            while upstream.seen().len() == before {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let limit = std::time::Duration::from_secs(20);
        tokio::time::timeout(limit, sent).await.expect("not sent");
    }
    held
}

/// What a refused request of `key` is told.
async fn refusal(gateway: &TestGateway, key: &str) -> String {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.post(gateway.url("/p/prov/v1/messages")).body("{}");
    let reply = request.header("x-api-key", key).send().await.unwrap();
    assert_eq!(reply.status().as_u16(), 429);
    let body: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    body["error"]["message"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_keys_own_cap_holds_in_place_of_the_configs_at_once() {
    let (upstream, gateway, [a, b]) = capped(1).await;
    let _first = hold(&upstream, &gateway, &a, 1).await;
    assert_eq!(
        refusal(&gateway, &a).await,
        "gateway key limit reached: 1 request at a time"
    );

    let set = ok(&gateway, &["key", "parallel", "1", "3"]).await;
    assert_eq!((set.stdout.as_str(), set.stderr.as_str()), ("", ""));
    let _more = hold(&upstream, &gateway, &a, 2).await;
    let said = refusal(&gateway, &a).await;
    assert_eq!(said, "gateway key limit reached: 3 requests at a time");
    // Another key is still held to the config's.
    let _other = hold(&upstream, &gateway, &b, 1).await;
    refusal(&gateway, &b).await;

    // Lower than what is under way: that goes on, and nothing is added.
    ok(&gateway, &["key", "parallel", "1", "2"]).await;
    let said = refusal(&gateway, &a).await;
    assert_eq!(said, "gateway key limit reached: 2 requests at a time");
    ok(&gateway, &["key", "parallel", "1", "default"]).await;
    let said = refusal(&gateway, &a).await;
    assert_eq!(said, "gateway key limit reached: 1 request at a time");
}

#[tokio::test]
async fn a_cap_can_be_lower_than_the_configs_and_be_a_projects() {
    let (upstream, gateway, [a, b]) = capped(9).await;
    ok(&gateway, &["project", "parallel", "app", "2"]).await;
    let _held = hold(&upstream, &gateway, &a, 2).await;

    let said = refusal(&gateway, &a).await;

    assert_eq!(said, "project limit reached: 2 requests at a time");
    let _other = hold(&upstream, &gateway, &b, 3).await;
    ok(&gateway, &["project", "parallel", "app", "default"]).await;
    let _more = hold(&upstream, &gateway, &a, 1).await;
}

#[tokio::test]
async fn caps_are_listed_and_kept_with_a_new_secret() {
    let (_upstream, gateway, _) = capped(9).await;
    ok(&gateway, &["key", "parallel", "1", "5"]).await;
    ok(&gateway, &["project", "parallel", "app", "7"]).await;
    ok(&gateway, &["key", "replace", "1"]).await;

    for (what, name, cap) in [("key", "a", "5"), ("project", "app", "7")] {
        let list = ok(&gateway, &[what, "list"]).await.stdout;
        let header = list.lines().next().unwrap();
        let at = header
            .split_whitespace()
            .position(|name| name == "PARALLEL");
        assert_eq!(row(&list, name)[at.unwrap()], cap, "{list}");
        let (_, listed) = admin(&gateway, "GET", &format!("/{what}s"), "").await;
        let listed: Vec<Value> = serde_json::from_str(&listed).unwrap();
        let field = if what == "key" { "label" } else { "name" };
        let found = listed.iter().find(|one| one[field] == name).unwrap();
        assert_eq!(found["parallel"].to_string(), cap);
        assert!(listed.iter().any(|one| one["parallel"].is_null()));
    }
}

#[tokio::test]
async fn a_cap_that_is_none_changes_nothing() {
    let (_upstream, gateway, _) = capped(9).await;
    let home = gateway.home.path();
    for (args, code, said) in [
        (
            ["key", "parallel", "1", "0"],
            1,
            "`parallel` must be 1 to 4096",
        ),
        (
            ["key", "parallel", "1", "4097"],
            1,
            "`parallel` must be 1 to 4096",
        ),
        (
            ["project", "parallel", "app", "0"],
            1,
            "`parallel` must be 1 to 4096",
        ),
        (["key", "parallel", "99", "5"], 1, "no such key"),
        (["project", "parallel", "nobody", "5"], 1, "no such project"),
        (
            ["key", "parallel", "1", "many"],
            2,
            "torii key parallel <id> <n>|default",
        ),
    ] {
        let ran = run_in(home, &args, b"").await;

        assert_eq!(ran.code, Some(code), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.contains(said), "{args:?}: {}", ran.stderr);
    }
    let keys = gateway.store.key_listing().await.unwrap();
    assert!(keys.iter().all(|key| key.parallel.is_none()));
}

/// A version from before would ignore a cap; one that never saw any may stay.
#[tokio::test]
async fn setting_a_cap_keeps_older_versions_out() {
    let (_upstream, gateway, _) = capped(9).await;
    let sql = "SELECT value FROM meta WHERE name = 'oldest_compatible'";
    let mark = async || gateway.db.rows(sql).await[0][0].text().unwrap().to_string();
    let (old, new) = if gateway.db.is_postgres() {
        ("2", "7")
    } else {
        ("5", "9")
    };
    ok(&gateway, &["key", "parallel", "1", "default"]).await;
    assert_eq!(mark().await, old);

    ok(&gateway, &["project", "parallel", "app", "5"]).await;

    assert_eq!(mark().await, new);
}
