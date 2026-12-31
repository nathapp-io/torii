//! `--json` on the listings, for scripts.

use serde_json::{Value, json};
use torii::clock::Clock;
use torii::refusals::Reason;

use super::common::TestGateway;
use super::support::*;

const LISTINGS: [&[&str]; 7] = [
    &["key", "list"],
    &["project", "list"],
    &["account", "list"],
    &["status"],
    &["usage"],
    &["refused"],
    &["requests"],
];

/// The one JSON value that the command prints.
async fn printed(gateway: &TestGateway, args: &[&str]) -> Value {
    let args = [args, &["--json"]].concat();
    let ran = ok(gateway, &args).await;
    assert_eq!(ran.stderr, "", "{args:?}");
    serde_json::from_str(&ran.stdout).unwrap_or_else(|_| panic!("{args:?}: {}", ran.stdout))
}

#[tokio::test]
async fn each_listing_prints_one_json_value_without_a_secret() {
    let (upstream, gateway) = setup().await;
    add_account(&gateway, "prov", "one", "sk-marker").await;
    let created = ok(&gateway, &["key", "create", "voice"]).await.stdout;
    let key = created.trim();
    answer(&upstream, 200, WITH_USAGE);
    assert_eq!(proxy(&gateway, key, "prov").await, 200);
    let now = gateway.clock.now();
    gateway.state.refusals.note(now, Some(1), Reason::Limit);
    // One field that only the listing itself has, and its value.
    let expected = [
        ("label", json!("voice")),
        ("name", json!("default")),
        ("state", json!("active")),
        ("requests", json!(1)),
        ("cost_usd", json!(10.0)),
        ("reason", json!("limit")),
        ("model", json!("claude-x")),
    ];

    for (args, (field, value)) in LISTINGS.into_iter().zip(expected) {
        let listed = printed(&gateway, args).await;

        let rows = listed.as_array().unwrap();
        assert_eq!(rows.len(), 1, "{args:?}: {listed}");
        assert_eq!(rows[0][field], value, "{args:?}: {listed}");
        let text = listed.to_string();
        for secret in ["torii_", "sk-marker"] {
            assert!(!text.contains(secret), "{args:?}: {text}");
        }
    }
}

#[tokio::test]
async fn an_empty_listing_is_an_empty_array() {
    let (_upstream, gateway) = setup().await;

    for args in LISTINGS {
        // The default project is always there.
        if args[0] != "project" {
            assert_eq!(printed(&gateway, args).await, json!([]), "{args:?}");
        }
    }
}

#[tokio::test]
async fn a_note_does_not_go_between_the_json() {
    let gateway = TestGateway::start("[ledger]\nkeep_days = 40\n").await;

    let ran = ok(&gateway, &["usage", "--since", "41d", "--json"]).await;

    assert!(ran.stderr.contains("kept for 40 days"), "{}", ran.stderr);
    assert_eq!(ran.stdout.trim(), "[]");
}

/// The answer is printed also when the account does not work.
#[tokio::test]
async fn an_account_test_prints_its_answer_and_fails_as_without_json() {
    let toml = "[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\ntest_path = \"models\"\n";
    let gateway = TestGateway::start(toml).await;
    gateway.account("prov", "one", "sk-marker").await;

    let args = ["account", "test", "1", "--json"];
    let ran = run_in(gateway.home.path(), &args, b"").await;

    assert_eq!(ran.code, Some(1), "{}", ran.stderr);
    let tested: Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(tested["verdict"], "not_reached");
    assert_eq!(tested["status"], Value::Null);
}
