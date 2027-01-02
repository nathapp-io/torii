//! What ChatGPT says in its replies of the limits of an account.

use super::*;

const LATER: &str = "1800018000";

fn limits(status: u16, five_hours: &str, week: &str) -> Canned {
    let headers = [
        // The longer one first, as some plans have it.
        ("x-codex-primary-used-percent", week),
        ("x-codex-primary-window-minutes", "10080"),
        ("x-codex-primary-reset-at", "1800259200"),
        ("x-codex-secondary-used-percent", five_hours),
        ("x-codex-secondary-window-minutes", "300"),
        ("x-codex-secondary-reset-at", LATER),
    ];
    Canned::new(status, &headers, vec![])
}

/// The limits of each account, in words.
async fn quota(gateway: &TestGateway) -> Vec<String> {
    let of = |account: &Value| {
        let limits = account["quota"].as_array().cloned().unwrap_or_default();
        let limits = limits
            .iter()
            .map(|one| format!("{} {}", one["limit"].as_str().unwrap(), one["percent"]));
        limits.collect::<Vec<_>>().join(", ")
    };
    listed(gateway).await.iter().map(of).collect()
}

#[tokio::test]
async fn the_limits_in_a_reply_are_noted_and_still_go_to_the_caller() {
    let s = setup("").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    s.upstream.enqueue(limits(200, "12.9", "40"));
    // One without the headers changes nothing.
    s.upstream.enqueue(Canned::new(200, &[], vec![]));

    let first = s.responses().await;
    let second = s.responses().await;

    assert_eq!(first.headers()["x-codex-secondary-used-percent"], "12.9");
    assert_eq!(first.headers()["x-codex-secondary-reset-at"], LATER);
    assert_eq!(second.status().as_u16(), 200);
    assert_eq!(quota(&s.gateway).await, ["5h 12, week 40"]);
}

#[tokio::test]
async fn a_refusal_for_want_of_quota_tells_it_of_its_own_account() {
    let s = setup("").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    sign_in(&s.gateway, &s.issuer, "two", "acct-2").await;
    s.upstream.enqueue(limits(429, "100", "70"));
    s.upstream.enqueue(limits(200, "3", "5"));

    assert_eq!(s.responses().await.status().as_u16(), 200);

    assert_eq!(quota(&s.gateway).await, ["5h 100, week 70", "5h 3, week 5"]);
}

#[tokio::test]
async fn a_new_sign_in_begins_with_nothing_known() {
    let s = setup("").await;
    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;
    s.upstream.enqueue(limits(200, "12", "40"));
    s.responses().await;

    sign_in(&s.gateway, &s.issuer, "one", "acct-1").await;

    assert_eq!(quota(&s.gateway).await, [""]);
}

/// Another provider has no business with these headers.
#[tokio::test]
async fn only_a_chatgpt_provider_is_read() {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.codex]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("codex", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    upstream.enqueue(limits(200, "12", "40"));

    let request = client().post(gateway.url("/p/codex/responses"));
    let reply = request.bearer_auth(key).body("{}").send().await.unwrap();

    assert_eq!(reply.status().as_u16(), 200);
    assert_eq!(quota(&gateway).await, [""]);
}
