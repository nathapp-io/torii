//! `torii requests`: single requests, the newest first.

use std::time::Duration;

use serde_json::{Value, json};
use torii::clock::Clock;
use torii::store::LedgerRow;
use torii::usage::Usage;
use torii::wire::Wire;

use super::common::{Canned, TestGateway};
use super::support::*;

const HOUR: Duration = Duration::from_secs(3600);

/// A request of the key, `ago`, with no counts and no cost.
fn request(gateway: &TestGateway, key_id: i64, ago: Duration) -> LedgerRow {
    LedgerRow {
        at: gateway.clock.now() - ago,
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
        usage: Usage::default(),
        cost_usd: None,
        billable: false,
        provider_request_id: None,
    }
}

fn cells(table: &str) -> Vec<Vec<&str>> {
    let lines = table.lines();
    lines
        .map(|line| line.split_whitespace().collect())
        .collect()
}

#[tokio::test]
async fn the_list_shows_a_request_just_made_and_no_secret() {
    let (upstream, gateway) = setup().await;
    let nothing = ok(&gateway, &["requests"]).await;
    add_account(&gateway, "prov", "one", "sk-marker").await;
    let key = gateway.key("voice").await;
    answer(&upstream, 200, WITH_USAGE);
    assert_eq!(proxy(&gateway, &key, "prov").await, 200);

    let listed = ok(&gateway, &["requests"]).await;

    assert!(
        nothing.stdout.contains("torii refused"),
        "{}",
        nothing.stdout
    );
    let lines = cells(&listed.stdout);
    let header = [
        "TIME", "KEY", "PROVIDER", "ACCOUNT", "MODEL", "STATUS", "END", "TOKENS", "COST_USD", "MS",
    ];
    assert_eq!(lines[0], header);
    let expected = [
        "2027-01-15T08:00:00Z",
        "voice",
        "prov",
        "one",
        "claude-x",
        "200",
        "-",
        "10",
        "10.000000",
    ];
    assert_eq!(lines[1][..9], expected);
    assert_eq!(lines.len(), 2);
    for secret in ["torii_", "sk-marker"] {
        assert!(!listed.stdout.contains(secret), "{}", listed.stdout);
    }
}

#[tokio::test]
async fn a_cut_reply_is_marked_and_counts_as_failed() {
    let (upstream, gateway) = setup().await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("voice").await;
    upstream.enqueue_truncated(Canned::new(200, &[], vec![b"{\"model\"".to_vec()]));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let sent = client
        .post(gateway.url("/p/prov/v1/messages"))
        .header("x-api-key", &key)
        .body("{}");
    let _ = sent.send().await.unwrap().bytes().await;
    // It is recorded when the gateway lets go of it, which may be later.
    let recorded = async {
        while !ok(&gateway, &["requests"]).await.stdout.contains("cut") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let recorded = tokio::time::timeout(Duration::from_secs(20), recorded).await;
    recorded.expect("the cut reply is not listed");
    gateway.store.record(request(&gateway, 1, HOUR));
    gateway.store.record(LedgerRow {
        status: 503,
        completed: false,
        ..request(&gateway, 1, 2 * HOUR)
    });

    let all = ok(&gateway, &["requests"]).await.stdout;
    let failed = ok(&gateway, &["requests", "--failed"]).await.stdout;

    let ends = |table: &str| -> Vec<(String, String)> {
        let lines = cells(table).into_iter().skip(1);
        lines
            .map(|line| (line[5].to_string(), line[6].to_string()))
            .collect()
    };
    let pair = |status: &str, end: &str| (status.to_string(), end.to_string());
    // The status says it already for the last one.
    let cut = pair("200", "cut");
    let error = pair("503", "-");
    assert_eq!(ends(&all), [cut.clone(), pair("200", "-"), error.clone()]);
    assert_eq!(ends(&failed), [cut, error]);
}

#[tokio::test]
async fn the_list_is_of_one_key_project_or_account() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["project", "create", "side"]).await;
    gateway.key("a").await;
    gateway.key_in("side", "b", None).await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.store.record(request(&gateway, 1, HOUR));
    gateway.store.record(LedgerRow {
        account_id: Some(1),
        ..request(&gateway, 2, 30 * HOUR)
    });

    let keys = async |args: &[&str]| -> Vec<String> {
        let args = [&["requests", "--since", "7d"], args].concat();
        let table = ok(&gateway, &args).await.stdout;
        let lines = table.lines().filter(|line| line.starts_with("20"));
        lines
            .map(|line| line.split_whitespace().nth(1).unwrap().to_string())
            .collect()
    };

    assert_eq!(keys(&[]).await, ["a", "b"]);
    assert_eq!(keys(&["--key", "1"]).await, ["a"]);
    assert_eq!(keys(&["--project", "side"]).await, ["b"]);
    assert_eq!(keys(&["--account", "1"]).await, ["b"]);
    assert_eq!(keys(&["--last", "1"]).await, ["a"]);
    let day = ok(&gateway, &["requests"]).await.stdout;
    assert_eq!(day.lines().count(), 2, "{day}");
}

#[tokio::test]
async fn what_cannot_be_asked_for_is_refused_and_not_repeated() {
    let (_upstream, gateway) = setup().await;
    let home = gateway.home.path();
    let cases: [(&[&str], i32, &str); 8] = [
        (&["--last", "0"], 1, "1 to 1000"),
        (&["--last", "1001"], 1, "1 to 1000"),
        (&["--since", "soon"], 1, "`since`"),
        (&["--since", "91d"], 1, "90 days"),
        (&["--project", "absent"], 1, "no such project"),
        (
            &["--key", "1", "--account", "1"],
            2,
            "usage: torii requests",
        ),
        // Pasted where an id belongs.
        (&["--key", "torii_marker"], 2, "usage: torii requests"),
        (&["torii_marker"], 2, "usage: torii requests"),
    ];

    for (args, code, says) in cases {
        let ran = run_in(home, &[&["requests"], args].concat(), b"").await;

        assert_eq!(ran.code, Some(code), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.contains(says), "{args:?}: {}", ran.stderr);
        assert!(!ran.stderr.contains("marker"), "{}", ran.stderr);
    }
    ok(&gateway, &["requests", "--since", "90d"]).await;
    let help = ok(&gateway, &["requests", "--help"]).await;
    assert!(help.stdout.contains("--failed"), "{}", help.stdout);
}

#[tokio::test]
async fn the_route_gives_what_is_not_known_as_null() {
    let (_upstream, gateway) = setup().await;
    gateway.key("a").await;
    gateway.store.record(LedgerRow {
        model: None,
        ..request(&gateway, 1, HOUR)
    });

    let (status, body) = admin(&gateway, "GET", "/requests?last=5", "").await;

    let mut body: Value = serde_json::from_str(&body).unwrap();
    let id = body[0]["id"].take();
    assert_eq!(id.as_str().map(str::len), Some(32), "{id}");
    let expected = json!([{
        "id": null, "provider_request_id": null,
        "at": "2027-01-15T07:00:00Z", "key": "a", "project": "default",
        "provider": "prov", "account": null, "model": null, "tag": null,
        "status": 200, "latency_ms": 5, "completed": true, "tokens": null,
        "cost_usd": null,
    }]);
    assert_eq!((status, body), (200, expected));
    for query in ["key=1&account=1", "key=x-sent", "other=1"] {
        let (status, body) = admin(&gateway, "GET", &format!("/requests?{query}"), "").await;
        assert_eq!(status, 400, "{query}: {body}");
        assert!(!body.contains("x-sent"), "{body}");
    }
}

#[tokio::test]
async fn control_characters_of_a_model_do_not_reach_the_terminal() {
    let (_upstream, gateway) = setup().await;
    gateway.key("a").await;
    gateway.store.record(LedgerRow {
        model: Some("m\u{1b}[31m\nx".to_string()),
        ..request(&gateway, 1, HOUR)
    });

    let table = ok(&gateway, &["requests"]).await.stdout;

    assert!(table.contains("m?[31m?x"), "{table}");
    assert_eq!(table.lines().count(), 2, "{table}");
}
