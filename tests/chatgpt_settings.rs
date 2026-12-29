//! The `[chatgpt]` table and `auth = "chatgpt"` at the gateway: an account is
//! skipped until a sign-in can use it, and a reload takes the table over.

mod common;

use common::{FakeUpstream, TestGateway, torii};

/// A `[providers.codex]` table at `upstream`, with `auth = "chatgpt"`.
fn codex(upstream: &FakeUpstream) -> String {
    format!(
        "[providers.codex]\nbase_url = \"http://{}\"\nauth = \"chatgpt\"\n",
        upstream.addr
    )
}

fn rewrite(gateway: &TestGateway, config: &str) {
    std::fs::write(gateway.home.path().join("config.toml"), config).unwrap();
}

/// `torii reload` from the CLI, and what it printed.
async fn reload_cli(gateway: &TestGateway) -> String {
    let home = gateway.home.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let output = torii(&home).arg("reload").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_chatgpt_provider_sends_nothing_and_disables_nothing_yet() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&codex(&upstream)).await;
    gateway.account("codex", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let reply = client
        .post(gateway.url("/p/codex/backend-api/codex/responses"))
        .header("x-api-key", &key)
        .body("{}")
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status().as_u16(), 503);
    assert!(upstream.seen().is_empty());
    let accounts = gateway.store.list_accounts(None).await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert!(accounts[0].enabled, "{accounts:?}");
}

#[tokio::test]
async fn reloading_only_the_chatgpt_client_id_prints_the_chatgpt_setting() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&codex(&upstream)).await;
    rewrite(
        &gateway,
        &format!(
            "{}\n[chatgpt]\nclient_id = \"example-client-id\"\n",
            codex(&upstream)
        ),
    );

    let printed = reload_cli(&gateway).await;

    assert_eq!(printed, "settings: chatgpt\n");
}

#[tokio::test]
async fn a_reloaded_chatgpt_client_id_is_in_use() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&codex(&upstream)).await;
    rewrite(
        &gateway,
        &format!(
            "{}\n[chatgpt]\nclient_id = \"example-client-id\"\n",
            codex(&upstream)
        ),
    );

    let printed = reload_cli(&gateway).await;

    assert_eq!(printed, "settings: chatgpt\n");
    let current = gateway.live.current();
    assert_eq!(
        current.chatgpt.client_id.as_deref(),
        Some("example-client-id")
    );
}

#[tokio::test]
async fn the_chatgpt_setting_is_named_after_stop_and_trusted_proxies() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&codex(&upstream)).await;
    let after = format!(
        "trusted_proxies = [\"192.0.2.10\"]\n\
         [stop]\nwait_secs = 2\n\
         [chatgpt]\nclient_id = \"example-client-id\"\n{}",
        codex(&upstream)
    );
    rewrite(&gateway, &after);

    let printed = reload_cli(&gateway).await;

    assert_eq!(printed, "settings: stop, trusted_proxies, chatgpt\n");
}

#[tokio::test]
async fn a_trailing_slash_on_the_default_issuer_is_no_change() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&codex(&upstream)).await;
    let after = format!(
        "[chatgpt]\nissuer = \"https://auth.openai.com/\"\n{}",
        codex(&upstream)
    );
    rewrite(&gateway, &after);

    let printed = reload_cli(&gateway).await;

    assert_eq!(printed, "nothing changed\n");
}
