//! A provider of which gateway keys reach only some paths.

mod common;

use std::process::Stdio;

use common::{ANY_PORT, FakeUpstream, TestDb, TestGateway, raw_send, torii_serve};
use reqwest::Method;
use serde_json::Value;

async fn setup(allow: &str) -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n{allow}",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-real").await;
    let key = gateway.key("caller").await;
    (upstream, gateway, key)
}

async fn send(gateway: &TestGateway, key: &str, method: Method, path: &str) -> (u16, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.request(method, gateway.url(path));
    let reply = request.header("x-api-key", key).send().await.unwrap();
    (reply.status().as_u16(), reply.text().await.unwrap())
}

#[tokio::test]
async fn a_path_that_is_not_allowed_is_403_and_goes_nowhere() {
    let (upstream, gateway, key) = setup("allow_paths = [\"inference\"]").await;

    for (method, path) in [
        (Method::GET, "/p/prov/v1/files"),
        (Method::DELETE, "/p/prov/v1/files/file-1"),
        (Method::DELETE, "/p/prov/v1/responses/x"),
    ] {
        let (status, body) = send(&gateway, &key, method, path).await;

        assert_eq!(status, 403, "{path}: {body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["error"]["type"], "gateway_forbidden");
        let message = "that path is not allowed for this provider";
        assert_eq!(body["error"]["message"], message);
    }
    assert!(upstream.seen().is_empty());

    let allowed = send(&gateway, &key, Method::POST, "/p/prov/v1/messages?beta=1").await;
    assert_eq!(allowed.0, 200, "{}", allowed.1);
    assert_eq!(upstream.seen()[0].path_and_query, "/v1/messages?beta=1");
}

/// A provider may take it for the method, and the path is allowed for another.
#[tokio::test]
async fn a_header_that_names_another_method_is_refused_where_paths_are_held() {
    for (allow, status) in [("allow_paths = [\"inference\"]", 403), ("", 200)] {
        let (upstream, gateway, key) = setup(allow).await;
        for name in [
            "X-HTTP-Method-Override",
            "x-http-method",
            "x-method-override",
        ] {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let request = client.post(gateway.url("/p/prov/v1/chat/completions"));
            let request = request.header("x-api-key", &key).header(name, "GET");

            assert_eq!(request.send().await.unwrap().status().as_u16(), status);
        }
        assert_eq!(upstream.seen().is_empty(), status == 403);
    }
}

/// It is refused before its body has come.
#[tokio::test]
async fn a_refused_path_does_not_wait_for_the_body() {
    let (upstream, gateway, key) = setup("allow_paths = [\"inference\"]").await;
    let headers = [("x-api-key", key.as_str()), ("content-length", "1000")];

    let sent = raw_send(&gateway.base, "POST", "/p/prov/v1/files", &headers);
    let limit = std::time::Duration::from_secs(10);
    let (status, _) = tokio::time::timeout(limit, sent).await.expect("it waits");

    assert_eq!(status, 403);
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn without_the_setting_every_path_is_forwarded() {
    let (upstream, gateway, key) = setup("").await;

    let sent = send(&gateway, &key, Method::GET, "/p/prov/v1/files").await;

    assert_eq!(sent.0, 200, "{}", sent.1);
    assert_eq!(upstream.seen()[0].path_and_query, "/v1/files");
}

/// The refusal says nothing to who has no key.
#[tokio::test]
async fn a_bad_key_is_401_on_any_path() {
    let (_upstream, gateway, _) = setup("allow_paths = [\"inference\"]").await;

    let sent = send(&gateway, "torii_nope", Method::GET, "/p/prov/v1/files").await;

    assert_eq!(sent.0, 401);
}

#[tokio::test]
async fn a_start_names_the_providers_that_are_open_to_every_path() {
    let home = tempfile::TempDir::new().unwrap();
    let config = format!(
        "{ANY_PORT}\n\
         [providers.open-one]\nbase_url = \"https://a.example.test\"\n\
         [providers.held]\nbase_url = \"https://b.example.test\"\nallow_paths = [\"inference\"]\n\
         [providers.plain]\nbase_url = \"http://127.0.0.1:1\"\nauth = \"none\"\n"
    );
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let db = TestDb::new(home.path()).await;
    common::give_key(home.path());
    let mut command = torii_serve(home.path());
    let mut child = command
        .envs(db.envs())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let lines = tokio::task::spawn_blocking(move || {
        use std::io::BufRead;
        let mut said = Vec::new();
        for line in std::io::BufReader::new(stderr).lines() {
            said.push(line.unwrap());
            if said.last().unwrap().contains("listening") {
                break;
            }
        }
        said
    });
    let limit = std::time::Duration::from_secs(30);
    let lines = tokio::time::timeout(limit, lines).await;
    child.kill().unwrap();
    child.wait().unwrap();
    let said = lines.expect("it did not start").unwrap().join("\n");

    let line = said.lines().find(|line| line.contains("allow_paths"));
    let line = line.unwrap_or_else(|| panic!("no line in {said}"));
    assert!(line.contains("WARN") && line.contains("open-one"), "{line}");
    for quiet in ["held", "plain", "openai-codex"] {
        assert!(!line.contains(quiet), "{line}");
    }
}
