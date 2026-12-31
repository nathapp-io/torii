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

#[tokio::test]
async fn an_unknown_field_in_a_body_is_refused() {
    let (_upstream, gateway) = setup().await;
    let made = json!({"label": "a"}).to_string();
    assert_eq!(admin(&gateway, "POST", "/keys", &made).await.0, 200);
    let cases = [
        ("POST", "/keys", json!({"label": "b", "extra": 1})),
        ("PATCH", "/keys/1", json!({"label": "b", "extra": 1})),
        ("POST", "/projects", json!({"name": "b", "extra": 1})),
        ("PATCH", "/projects/default", json!({"extra": 1})),
        (
            "PUT",
            "/projects/default/limits",
            json!({"limits": [], "extra": 1}),
        ),
    ];

    for (method, target, body) in cases {
        let (status, reply) = admin(&gateway, method, target, &body.to_string()).await;

        assert_eq!(status, 400, "{method} {target}: {reply}");
        let refused = "the request body is not valid for this route";
        assert!(reply.contains(refused), "{method} {target}: {reply}");
    }
    let keys = gateway.store.list_keys().await.unwrap();
    assert_eq!((keys.len(), keys[0].label.as_str()), (1, "a"));
    assert_eq!(gateway.store.project_listing().await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_routes_of_projects_and_keys_answer_with_the_store_s_words() {
    let (_upstream, gateway) = setup().await;
    let project = json!({"name": "p", "providers": ["prov"]}).to_string();
    assert_eq!(admin(&gateway, "POST", "/projects", &project).await.0, 200);
    let key = json!({"label": "a", "project": "p"}).to_string();
    assert_eq!(admin(&gateway, "POST", "/keys", &key).await.0, 200);
    let both = json!({"providers": ["prov"], "all_providers": true});
    let none = json!({});
    let no_key = "no such key";
    let no_project = "no such project";
    let cases = [
        ("PATCH", "/keys/9", json!({"label": "b"}), 404, no_key),
        ("PATCH", "/keys/x", json!({"label": "b"}), 404, no_key),
        ("POST", "/keys/9/replace", none.clone(), 404, no_key),
        ("DELETE", "/keys/9", none.clone(), 404, no_key),
        ("DELETE", "/keys/x", none.clone(), 404, no_key),
        (
            "PATCH",
            "/projects/q",
            json!({"name": "r"}),
            404,
            no_project,
        ),
        ("DELETE", "/projects/q", none.clone(), 404, no_project),
        (
            "POST",
            "/projects",
            json!({"name": "p"}),
            409,
            "already exists",
        ),
        ("DELETE", "/projects/p", none.clone(), 409, "still has keys"),
        ("DELETE", "/projects/default", none, 409, "default project"),
        (
            "PATCH",
            "/keys/1",
            json!({"providers": ["other"]}),
            400,
            "not allowed",
        ),
        ("PATCH", "/keys/1", both.clone(), 400, "all_providers"),
        ("PATCH", "/projects/p", both, 400, "all_providers"),
    ];

    for (method, target, body, status, named) in cases {
        let (found, reply) = admin(&gateway, method, target, &body.to_string()).await;

        assert_eq!(found, status, "{method} {target} {body}: {reply}");
        let error: Value = serde_json::from_str(&reply).unwrap();
        let message = error["error"].as_str().unwrap();
        assert!(message.contains(named), "{target} {body}: {message}");
    }
    let (_, listed) = admin(&gateway, "GET", "/projects", "").await;
    let listed: Value = serde_json::from_str(&listed).unwrap();
    let p = json!({
        "id": 2, "name": "p", "enabled": true, "keys": 1,
        "providers": ["prov"], "limits": [],
        "uncounted": "allow", "stopped_until": null, "parallel": null,
    });
    assert_eq!(listed[1], p);
}

/// On PostgreSQL only: SQLite in WAL mode does not hold readers back.
#[tokio::test]
async fn a_held_report_leaves_requests_answered() {
    let (_upstream, gateway) = setup().await;
    if !gateway.db.is_postgres() {
        return;
    }
    gateway.account("prov", "one", "sk-marker").await;
    let key = gateway.key("caller").await;
    // Only a report reads the ledger for a key without limits.
    let mut held = gateway.db.hold_writes("ledger").await;
    held.execute("LOCK TABLE ledger IN ACCESS EXCLUSIVE MODE")
        .await;
    let report = || admin(&gateway, "GET", "/usage", "");
    let reports = async { tokio::join!(report(), report(), report()) };
    let meanwhile = async {
        // Two run; the third waits for its turn.
        gateway.db.until_waiting("ledger", 2).await;
        assert_eq!(proxy(&gateway, &key, "prov").await, 200);
        held.release().await;
    };

    let ((first, second, third), ()) = tokio::join!(reports, meanwhile);

    assert_eq!([first.0, second.0, third.0], [200, 200, 200]);
}
