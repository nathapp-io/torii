//! Requests the gateway answers itself. None of them may reach the upstream.

use serde_json::Value;

use crate::common::raw_send;
use crate::common::{FakeUpstream, TestGateway};
use crate::{client, raw_request, setup};

async fn status_and_body(request: reqwest::RequestBuilder) -> (u16, Value) {
    let reply = request.send().await.unwrap();
    let status = reply.status().as_u16();
    let body = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    (status, body)
}

#[tokio::test]
async fn rejects_missing_or_unknown_key_with_401() {
    let (upstream, gateway, _) = setup("").await;
    let url = gateway.url("/p/prov/models");

    let missing = status_and_body(client().get(&url)).await;
    let unknown = status_and_body(client().get(&url).bearer_auth("torii_nope")).await;
    let foreign = status_and_body(client().get(&url).bearer_auth("sk-real")).await;

    assert_eq!(missing.0, 401);
    assert_eq!(missing.1["error"]["type"], "gateway_unauthorized");
    assert_eq!(missing, unknown);
    assert_eq!(missing, foreign);
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn a_malformed_key_is_refused_without_the_database() {
    let (upstream, gateway, _) = setup("").await;
    let url = gateway.url("/p/prov/models");
    let rename = "ALTER TABLE gateway_keys RENAME TO gone";
    gateway.db.execute(rename, rename).await;
    let formed = format!("torii_{}", "a".repeat(43));

    let malformed = status_and_body(client().get(&url).bearer_auth("torii_nope")).await;
    let unknown = status_and_body(client().get(&url).bearer_auth(formed)).await;

    assert_eq!(malformed.0, 401);
    assert_eq!(malformed.1["error"]["type"], "gateway_unauthorized");
    assert_eq!(unknown.0, 500);
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn rejects_disabled_key_with_401() {
    let (upstream, gateway, key) = setup("").await;
    let url = gateway.url("/p/prov/models");
    let id = gateway.store.list_keys().await.unwrap()[0].id;
    gateway.store.set_key_enabled(id, false).await.unwrap();

    let disabled = status_and_body(client().get(&url).bearer_auth(&key)).await;
    let unknown = status_and_body(client().get(&url).bearer_auth("torii_nope")).await;

    assert_eq!(disabled.0, 401);
    assert_eq!(disabled, unknown);
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn rejects_provider_outside_allow_list_with_403() {
    let (upstream, gateway, _) = setup("").await;
    let allowed = ["other".to_string()];
    let (_, key) = gateway
        .store
        .create_key("narrow", Some(&allowed))
        .await
        .unwrap();

    for path in ["/p/prov/models", "/p/absent/models"] {
        let (status, body) =
            status_and_body(client().get(gateway.url(path)).bearer_auth(&key)).await;
        assert_eq!(status, 403, "{path}");
        assert_eq!(body["error"]["type"], "gateway_forbidden");
    }
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn unknown_provider_is_404_and_no_account_is_503() {
    let gateway = TestGateway::start(
        "[providers.empty]\nbase_url = \"http://127.0.0.1:1\"\n\
         [providers.off]\nbase_url = \"http://127.0.0.1:1\"",
    )
    .await;
    gateway.account("off", "one", "sk-real").await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    gateway
        .store
        .set_account_enabled(id, false, None)
        .await
        .unwrap();
    let key = gateway.key("caller").await;
    let get = |path: &str| status_and_body(client().get(gateway.url(path)).bearer_auth(&key));

    let unknown = get("/p/absent/models").await;
    assert_eq!(unknown.0, 404);
    assert_eq!(unknown.1["error"]["type"], "gateway_unknown_provider");
    for path in ["/p/empty/models", "/p/off/models"] {
        let reply = get(path).await;
        assert_eq!(reply.0, 503, "{path}");
        assert_eq!(reply.1["error"]["type"], "gateway_no_account");
    }
}

/// The first enabled account cannot be used, so nothing is forwarded.
async fn assert_account_unusable(upstream: &FakeUpstream, gateway: &TestGateway, key: &str) {
    let request = client().get(gateway.url("/p/prov/models")).bearer_auth(key);

    let (status, body) = status_and_body(request).await;

    assert_eq!(status, 503);
    assert_eq!(body["error"]["type"], "gateway_no_account");
    assert!(!body.to_string().contains("sk-"));
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn secret_that_is_not_a_header_value_is_503_and_not_forwarded() {
    let (upstream, gateway, key) = setup("").await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    gateway
        .store
        .set_account_enabled(id, false, None)
        .await
        .unwrap();
    gateway.account("prov", "broken", "sk-bad\nvalue").await;

    assert_account_unusable(&upstream, &gateway, &key).await;
}

#[tokio::test]
async fn secret_sealed_under_another_key_is_503_and_not_forwarded() {
    let (upstream, gateway, key) = setup("").await;
    let id = gateway.store.list_accounts(None).await.unwrap()[0].id;
    gateway
        .store
        .set_account_enabled(id, false, None)
        .await
        .unwrap();
    // `account` creates a new master key, which the running gateway never saw.
    std::fs::remove_file(gateway.home.path().join("master.key")).unwrap();
    gateway.account("prov", "foreign", "sk-other").await;
    assert_account_unusable(&upstream, &gateway, &key).await;
}

#[tokio::test]
async fn unreachable_upstream_is_502() {
    let gateway = TestGateway::start("[providers.down]\nbase_url = \"http://127.0.0.1:1\"").await;
    gateway.account("down", "one", "sk-real").await;
    let key = gateway.key("caller").await;

    let request = client()
        .get(gateway.url("/p/down/models?secret=hidden"))
        .bearer_auth(&key);
    let (status, body) = status_and_body(request).await;

    assert_eq!(status, 502);
    assert_eq!(body["error"]["type"], "gateway_upstream_unavailable");
    assert!(!body.to_string().contains("hidden"));
}

async fn assert_all_400(targets: &[&str]) {
    let (upstream, gateway, key) = setup("").await;
    for target in targets {
        let headers = [("x-api-key", key.as_str())];
        let (status, reply) = raw_request(&gateway.base, target, &headers).await;
        assert_eq!(status, 400, "{target}");
        assert!(reply.contains("gateway_bad_request"), "{target}: {reply}");
    }
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn path_traversal_is_400() {
    assert_all_400(&[
        "/p/prov/../x",
        "/p/prov/%2e%2e/x",
        "/p/prov/%2E%2e/x",
        "/p/prov/%2E./x",
        "/p/prov/.%2e/x",
        "/p/prov/v1/a%2F..%2Fx",
        "/p/prov/http://evil.test/x",
        "/p/prov//evil.test/x",
        "/p/prov/v1/./messages",
        "/p/prov/a\\..\\x",
        "/p/prov/a%5cx",
    ])
    .await;
}

#[tokio::test]
async fn over_encoded_path_is_400() {
    assert_all_400(&[
        "/p/prov/v1/%6dessages",
        "/p/prov/v1/chat/%63ompletions",
        "/p/prov/v1/a%00",
        "/p/prov/v1/a%2",
        "/p/prov/v1/a%zz",
        "/p/prov/v1%2Fmessages",
        "/p/prov/v1%2fmessages",
        "/p/prov/v1%5Cmessages",
    ])
    .await;
}

#[tokio::test]
async fn trace_and_connect_are_405_and_never_forwarded() {
    let (upstream, gateway, key) = setup("").await;
    let headers = [("x-api-key", key.as_str())];

    for method in ["TRACE", "CONNECT", "trace", "TRACK"] {
        let (status, reply) =
            raw_send(&gateway.base, method, "/p/prov/v1/messages", &headers).await;

        assert_eq!(status, 405, "{method}");
        assert!(
            reply.contains("gateway_method_not_allowed"),
            "{method}: {reply}"
        );
    }
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn the_listed_methods_are_forwarded() {
    let (upstream, gateway, key) = setup("").await;
    let methods = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

    for method in methods {
        let headers = [("x-api-key", key.as_str())];
        let (status, _) = raw_send(&gateway.base, method, "/p/prov/models", &headers).await;
        assert_eq!(status, 200, "{method}");
    }

    let seen: Vec<String> = upstream.seen().into_iter().map(|s| s.method).collect();
    assert_eq!(seen, methods);
}

#[tokio::test]
async fn gateway_key_in_query_is_400_and_never_forwarded() {
    let (upstream, gateway, key) = setup("").await;

    // As it is, in percent code, in that of percent code, and with a code whose
    // digits are codes.
    for written in [
        "torii_abc",
        "%74orii_abc",
        "%74%6F%72%69%69%5fabc",
        "%2574orii%255Fabc",
        "%%37%34orii_abc",
        "100%&a=%7&b=%zz&c=tor%69i_abc",
    ] {
        let request = client()
            .get(gateway.url(&format!("/p/prov/models?key={written}")))
            .header("x-api-key", &key);
        let (status, body) = status_and_body(request).await;

        assert_eq!(status, 400, "{written}");
        assert_eq!(body["error"]["type"], "gateway_bad_request");
        assert_eq!(
            body["error"]["message"],
            "gateway keys are not accepted in the query string"
        );
    }
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn gateway_key_in_path_is_400_and_never_forwarded() {
    let (upstream, gateway, key) = setup("").await;

    for written in [
        "torii_abc/models",
        "v1/torii_abc",
        "v1/x:torii_abc",
        "v1/a%2574orii_b",
    ] {
        let request = client()
            .get(gateway.url(&format!("/p/prov/{written}")))
            .header("x-api-key", &key);
        let (status, body) = status_and_body(request).await;

        assert_eq!(status, 400, "{written}");
        assert_eq!(body["error"]["type"], "gateway_bad_request");
        assert_eq!(
            body["error"]["message"],
            "gateway keys are not accepted in the path"
        );
    }
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn error_body_uses_the_addressed_wire_shape() {
    let (_, gateway, _) = setup("").await;

    let anthropic = status_and_body(client().post(gateway.url("/p/prov/v1/messages"))).await;
    let openai = status_and_body(client().post(gateway.url("/p/prov/chat/completions"))).await;

    assert_eq!(anthropic.0, 401);
    assert_eq!(anthropic.1["type"], "error");
    assert_eq!(openai.1["error"]["code"], "gateway_unauthorized");
}

#[tokio::test]
async fn healthz_needs_no_key_and_says_only_ok() {
    let (upstream, gateway, _) = setup("").await;

    let reply = client().get(gateway.url("/healthz")).send().await.unwrap();

    assert_eq!(reply.status(), 200);
    assert_eq!(reply.text().await.unwrap(), "ok");
    assert!(upstream.seen().is_empty());
}
