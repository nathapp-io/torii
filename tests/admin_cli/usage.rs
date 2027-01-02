//! `torii usage` of some of the requests, by two groupings, and as CSV.

use std::time::Duration;

use serde_json::Value;
use torii::clock::Clock;
use torii::store::LedgerRow;
use torii::usage::Usage;
use torii::wire::Wire;

use super::common::TestGateway;
use super::support::*;

/// A request of the key a minute ago, to `prov` for the model `small`, with 10
/// tokens and a cost of half a dollar.
fn request(gateway: &TestGateway, key_id: i64) -> LedgerRow {
    LedgerRow {
        at: gateway.clock.now() - Duration::from_secs(60),
        key_id,
        project_id: 0,
        tag: None,
        provider: "prov".to_string(),
        account_id: None,
        wire: Wire::AnthropicMessages,
        model: Some("small".to_string()),
        status: 200,
        latency_ms: 5,
        completed: true,
        usage: Usage {
            output: Some(10),
            ..Usage::default()
        },
        cost_usd: Some(0.5),
        billable: true,
        provider_request_id: None,
    }
}

struct Made {
    stays: i64,
    account: i64,
}

/// Two requests of `a` in the project `app`, one of them to `other` for the
/// model `large`; one of the deleted `b` in `app`; and one of `c` in `default`,
/// which alone an account answered.
async fn requests(gateway: &TestGateway) -> Made {
    let store = &gateway.store;
    store.create_project("app", None, &[]).await.unwrap();
    gateway.account("prov", "one", "sk-marker").await;
    let accounts = store.list_accounts(Some("prov")).await.unwrap();
    let account = &accounts[0];
    let key = async |project: &str, label: &str| {
        let made = store.create_key_in(project, label, None, &[]).await;
        made.unwrap().0.id
    };
    let (stays, deleted, other) = (
        key("app", "a").await,
        key("app", "b").await,
        key("default", "c").await,
    );
    let rows = [
        request(gateway, stays),
        LedgerRow {
            provider: "other".to_string(),
            model: Some("large".to_string()),
            ..request(gateway, stays)
        },
        request(gateway, deleted),
        LedgerRow {
            account_id: Some(account.id),
            ..request(gateway, other)
        },
    ];
    for row in rows {
        store.record(row);
    }
    store.delete_key(deleted).await.unwrap();
    Made {
        stays,
        account: account.id,
    }
}

/// The first cell of each row below the header, with its requests.
async fn keys(gateway: &TestGateway, args: &[&str]) -> Vec<(String, String)> {
    let args = [&["usage"], args].concat();
    let ran = ok(gateway, &args).await;
    let rows = ran.stdout.lines().skip(1);
    rows.map(|line| {
        // A deleted key has two words.
        let cells: Vec<&str> = line.split("  ").filter(|cell| !cell.is_empty()).collect();
        (cells[0].trim().to_string(), cells[1].trim().to_string())
    })
    .collect()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(key, requests)| (key.to_string(), requests.to_string()))
        .collect()
}

#[tokio::test]
async fn usage_of_what_is_asked_for_only() {
    let (_upstream, gateway) = setup().await;
    let made = requests(&gateway).await;
    let (stays, account) = (made.stays.to_string(), made.account.to_string());

    let all = keys(&gateway, &[]).await;
    let key = keys(&gateway, &["--key", &stays]).await;
    let project = keys(&gateway, &["--project", "app"]).await;
    let by_account = keys(&gateway, &["--account", &account]).await;
    let provider = keys(&gateway, &["--provider", "other"]).await;
    let model = keys(&gateway, &["--model", "small"]).await;
    let live = keys(&gateway, &["--hide-deleted"]).await;
    let two = keys(&gateway, &["--project", "app", "--model", "small"]).await;

    assert_eq!(
        all,
        pairs(&[("a", "2"), ("b#2 (deleted)", "1"), ("c", "1")])
    );
    assert_eq!(key, pairs(&[("a", "2")]));
    assert_eq!(project, pairs(&[("a", "2"), ("b#2 (deleted)", "1")]));
    assert_eq!(by_account, pairs(&[("c", "1")]));
    assert_eq!(provider, pairs(&[("a", "1")]));
    assert_eq!(
        model,
        pairs(&[("a", "1"), ("b#2 (deleted)", "1"), ("c", "1")])
    );
    assert_eq!(live, pairs(&[("a", "2"), ("c", "1")]));
    assert_eq!(two, pairs(&[("a", "1"), ("b#2 (deleted)", "1")]));
}

#[tokio::test]
async fn usage_by_two_groupings_has_a_column_for_each() {
    let (_upstream, gateway) = setup().await;
    requests(&gateway).await;

    let args = ["usage", "--by", "key", "--then", "model", "--hide-deleted"];
    let ran = ok(&gateway, &args).await;

    let lines: Vec<Vec<&str>> = ran
        .stdout
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    let header = [
        "KEY",
        "MODEL",
        "REQUESTS",
        "TOKENS",
        "COST_USD",
        "UNKNOWN_USAGE",
    ];
    assert_eq!(lines[0], header);
    assert_eq!(lines[1], ["a", "large", "1", "10", "0.5000", "0"]);
    assert_eq!(lines[2], ["a", "small", "1", "10", "0.5000", "0"]);
    assert_eq!(lines[3], ["c", "small", "1", "10", "0.5000", "0"]);
    assert_eq!(lines.len(), 4);
}

#[tokio::test]
async fn usage_as_csv_and_as_json() {
    let (_upstream, gateway) = setup().await;
    requests(&gateway).await;

    let plain = ok(&gateway, &["usage", "--provider", "other", "--csv"]).await;
    let two = ok(
        &gateway,
        &["usage", "--by", "project", "--then", "provider", "--csv"],
    )
    .await;
    let json = ok(&gateway, &["usage", "--by", "key", "--json"]).await;
    let json_two = ok(
        &gateway,
        &["usage", "--then", "model", "--key", "1", "--json"],
    )
    .await;
    let nothing = ok(&gateway, &["usage", "--model", "none", "--csv"]).await;

    assert_eq!(
        plain.stdout,
        "key,requests,tokens,cost_usd,unknown_usage,counted,unpriced\n\
         a,1,10,0.5,0,1,0\n"
    );
    assert_eq!(
        two.stdout,
        "project,provider,requests,tokens,cost_usd,unknown_usage,counted,unpriced\n\
         app,other,1,10,0.5,0,1,0\n\
         app,prov,2,20,1,0,2,0\n\
         default,prov,1,10,0.5,0,1,0\n"
    );
    assert_eq!(
        nothing.stdout,
        "key,requests,tokens,cost_usd,unknown_usage,counted,unpriced\n"
    );
    // One grouping is told as before, so that a script reads what it read.
    let json: Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(json[0]["group"], "a");
    assert!(json[0].get("then").is_none(), "{json}");
    let json_two: Value = serde_json::from_str(&json_two.stdout).unwrap();
    let pair = |row: &Value| (row["group"].to_string(), row["then"].to_string());
    assert_eq!(pair(&json_two[0]), ("\"a\"".into(), "\"large\"".into()));
}

#[tokio::test]
async fn csv_cells_are_not_taken_for_formulas_or_columns() {
    let (_upstream, gateway) = setup().await;
    let made = requests(&gateway).await;
    for tag in ["=1+1", "a,b", "say \"hi\"", "two\nlines"] {
        gateway.store.record(LedgerRow {
            tag: Some(tag.to_string()),
            ..request(&gateway, made.stays)
        });
    }

    let ran = ok(&gateway, &["usage", "--by", "tag", "--csv"]).await;

    let lines: Vec<&str> = ran.stdout.lines().collect();
    let names: Vec<&str> = lines[1..]
        .iter()
        .map(|line| line.rsplitn(7, ',').last().unwrap())
        .collect();
    assert_eq!(
        names,
        ["-", "'=1+1", "\"a,b\"", "\"say \"\"hi\"\"\"", "two?lines"]
    );
}

#[tokio::test]
async fn usage_refuses_what_it_cannot_do() {
    let (_upstream, gateway) = setup().await;
    requests(&gateway).await;
    let cases: [(&[&str], &str); 5] = [
        (&["--by", "key", "--then", "key"], "--then"),
        (&["--then", "cost"], "--then"),
        (&["--project", "nope"], "no such project"),
        (&["--csv", "--json"], "--json"),
        (&["--key", "alpha"], "--key"),
    ];

    for (args, said) in cases {
        let args = [&["usage"], args].concat();
        let ran = run_in(gateway.home.path(), &args, b"").await;
        assert_ne!(ran.code, Some(0), "{args:?}");
        assert_eq!(ran.stdout, "", "{args:?}");
        assert!(ran.stderr.contains(said), "{args:?}: {}", ran.stderr);
    }
    let (status, _) = admin(&gateway, "GET", "/usage?then=model&by=model", "").await;
    assert_eq!(status, 400);
    let (status, _) = admin(&gateway, "GET", "/usage?live_keys=maybe", "").await;
    assert_eq!(status, 400);
}
