//! What the admin API accepts, and where it can be reached.

use serde_json::{Value, json};

use super::support::*;

#[tokio::test]
async fn bad_requests_get_a_json_error_and_change_nothing() {
    let (_upstream, gateway) = setup().await;
    let long = "a".repeat(65);
    let secret = "sk-marker";
    let cases = [
        (
            "POST",
            "/keys",
            json!({"label": "a", "extra": secret}),
            400,
            "",
        ),
        ("POST", "/keys", json!({"label": ""}), 400, "label"),
        ("POST", "/keys", json!({"label": long}), 400, "label"),
        ("POST", "/keys", json!({"label": "A b"}), 400, "label"),
        (
            "POST",
            "/keys",
            json!({"label": "a", "providers": ["nope"]}),
            400,
            "providers",
        ),
        (
            "POST",
            "/keys",
            json!({"label": "a", "limits": ["x"]}),
            400,
            "limits",
        ),
        ("POST", "/keys", json!({"label": 7}), 400, ""),
        ("PUT", "/keys/1/limits", json!({"limits": []}), 404, "key"),
        ("PUT", "/keys/x/limits", json!({"limits": []}), 404, "key"),
        (
            "POST",
            "/accounts",
            json!({"provider": "prov", "name": "A", "secret": secret}),
            400,
            "name",
        ),
        (
            "POST",
            "/accounts",
            json!({"provider": "no", "name": "a", "secret": secret}),
            404,
            "provider",
        ),
        (
            "POST",
            "/accounts",
            json!({"provider": "prov", "name": "a", "secret": "a\nb"}),
            400,
            "secret",
        ),
        (
            "POST",
            "/accounts",
            json!({"provider": "prov", "name": "a", "secret": secret, "x": 1}),
            400,
            "",
        ),
        (
            "PUT",
            "/providers/nope/order",
            json!({"names": []}),
            404,
            "provider",
        ),
        ("GET", "/usage?by=cost", json!(null), 400, ""),
        ("GET", "/usage?colour=red", json!(null), 400, ""),
        ("GET", "/nothing", json!(null), 404, ""),
        ("DELETE", "/keys", json!(null), 405, ""),
    ];

    for (method, target, body, status, named) in cases {
        let (found, reply) = admin(&gateway, method, target, &body.to_string()).await;

        assert_eq!(found, status, "{method} {target} {body}: {reply}");
        let error: Value = serde_json::from_str(&reply).unwrap();
        let message = error["error"].as_str().unwrap();
        assert!(message.contains(named), "{target} {body}: {message}");
        assert!(!reply.contains(secret), "{reply}");
    }
    assert!(gateway.store.list_keys().await.unwrap().is_empty());
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn names_already_taken_are_a_conflict() {
    let (_upstream, gateway) = setup().await;
    let key = json!({"label": "a.b_c-1"}).to_string();
    let account = json!({"provider": "prov", "name": "one", "secret": "sk-x"}).to_string();

    for (target, body) in [("/keys", key), ("/accounts", account)] {
        assert_eq!(admin(&gateway, "POST", target, &body).await.0, 200);
        assert_eq!(admin(&gateway, "POST", target, &body).await.0, 409);
    }
    let (_, listed) = admin(&gateway, "GET", "/keys", "").await;
    assert!(
        !listed.contains("torii_") && !listed.contains("hash"),
        "{listed}"
    );
    let (_, listed) = admin(&gateway, "GET", "/accounts", "").await;
    assert!(
        !listed.contains("sk-x") && !listed.contains("secret"),
        "{listed}"
    );
}

#[tokio::test]
async fn the_data_listener_does_not_serve_the_admin_api() {
    let (_upstream, gateway) = setup().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    for path in ["/keys", "/accounts", "/status", "/usage"] {
        let reply = client.get(gateway.url(path)).send().await.unwrap();
        assert_eq!(reply.status(), 404, "{path}");
    }
    let create = client
        .post(gateway.url("/keys"))
        .body(r#"{"label":"a"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(create.status(), 404);
    assert!(gateway.store.list_keys().await.unwrap().is_empty());
}
