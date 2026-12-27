//! What the project of a gateway key, and a change to the key, do to requests.

mod common;

use std::time::Duration;

use common::{Canned, FakeUpstream, TestGateway};
use serde_json::{Value, json};
use torii::limits::parse_rule;
use torii::store::{GatewayKey, KeyChange, Providers};

const ALLOWED: &str = "/p/prov/v1/messages";
const OTHER: &str = "/p/other/v1/messages";
const FORBIDDEN: &str = "this key may not use that provider";

/// The gateway clock starts on Friday 2027-01-15 at 08:00 UTC.
const TO_MIDNIGHT: &str = "57600";

/// Ten tokens; 10 USD at the price below.
const WITH_USAGE: &str = r#"{"model":"claude-x","usage":{"input_tokens":4,"output_tokens":6}}"#;

async fn setup() -> (FakeUpstream, TestGateway) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{0}\"\n\
         [providers.prov.prices]\n\
         claude-x = {{ input = 1000000.0, output = 1000000.0 }}\n\
         [providers.other]\nbase_url = \"http://{0}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "one", "sk-marker").await;
    gateway.account("other", "one", "sk-marker").await;
    (upstream, gateway)
}

async fn project(gateway: &TestGateway, name: &str, providers: &[&str]) -> i64 {
    let providers: Vec<String> = providers.iter().map(|name| name.to_string()).collect();
    let made = gateway.store.create_project(name, Some(&providers), &[]);
    made.await.unwrap().id
}

fn only(providers: &[&str]) -> Option<Providers> {
    let providers = providers.iter().map(|name| name.to_string()).collect();
    Some(Providers::Only(providers))
}

/// The status and body of a request. The upstream has a reply for it, which
/// only a forwarded request takes.
async fn post(
    upstream: &FakeUpstream,
    gateway: &TestGateway,
    key: &str,
    path: &str,
) -> (u16, String) {
    upstream.enqueue(Canned::new(200, &[], vec![b"{}".to_vec()]));
    let reply = send(gateway, key, path).await;
    (reply.status().as_u16(), reply.text().await.unwrap())
}

async fn send(gateway: &TestGateway, key: &str, path: &str) -> reqwest::Response {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.post(gateway.url(path)).header("x-api-key", key);
    request.body("{}").send().await.unwrap()
}

/// The status of a request whose whole reply has been read. The upstream's
/// own reply, `{}`, is given to what is forwarded.
async fn status(gateway: &TestGateway, key: &str) -> u16 {
    let reply = send(gateway, key, ALLOWED).await;
    let status = reply.status().as_u16();
    reply.bytes().await.unwrap();
    status
}

/// The `retry-after` and body of a request that a limit refuses.
async fn refused(gateway: &TestGateway, key: &str) -> (String, Value) {
    let reply = send(gateway, key, ALLOWED).await;
    assert_eq!(reply.status().as_u16(), 429);
    let wait = reply.headers()["retry-after"].to_str().unwrap().to_string();
    let body = reply.bytes().await.unwrap();
    (wait, serde_json::from_slice(&body).unwrap())
}

fn limit_body(message: &str) -> Value {
    json!({
        "type": "error",
        "error": {"type": "gateway_limit_exceeded", "message": message},
    })
}

/// A new project whose keys share these rules.
async fn shared(gateway: &TestGateway, name: &str, rules: &[&str]) {
    let rules: Vec<_> = rules.iter().map(|r| parse_rule(r).unwrap()).collect();
    let made = gateway.store.create_project(name, None, &rules);
    made.await.unwrap();
}

/// A new key of a project, with these rules of its own.
async fn member(
    gateway: &TestGateway,
    project: &str,
    label: &str,
    rules: &[&str],
) -> (GatewayKey, String) {
    let rules: Vec<_> = rules.iter().map(|r| parse_rule(r).unwrap()).collect();
    let made = gateway.store.create_key_in(project, label, None, &rules);
    made.await.unwrap()
}

#[tokio::test]
async fn a_disabled_project_refuses_its_keys_like_an_unknown_key() {
    let (upstream, gateway) = setup().await;
    project(&gateway, "p", &["prov"]).await;
    let key = gateway.key_in("p", "a", None).await;
    let unknown = post(&upstream, &gateway, "torii_made-up", ALLOWED).await;
    gateway.store.set_project_enabled("p", false).await.unwrap();

    let refused = post(&upstream, &gateway, &key, ALLOWED).await;
    // The same whatever the key asks for.
    let elsewhere = post(&upstream, &gateway, &key, OTHER).await;

    assert_eq!(refused.0, 401);
    assert!(refused.1.contains("gateway_unauthorized"), "{}", refused.1);
    assert_eq!(refused, unknown);
    assert_eq!(elsewhere, unknown);
    assert!(upstream.seen().is_empty());
    gateway.store.set_project_enabled("p", true).await.unwrap();
    assert_eq!(post(&upstream, &gateway, &key, ALLOWED).await.0, 200);
}

#[tokio::test]
async fn a_request_must_be_allowed_by_key_and_project() {
    let (upstream, gateway) = setup().await;
    project(&gateway, "p", &["prov"]).await;
    project(&gateway, "both", &["prov", "other"]).await;
    let open = gateway.key_in("p", "open", None).await;
    let narrow = gateway.key_in("both", "narrow", Some(&["prov"])).await;

    for key in [open, narrow] {
        assert_eq!(post(&upstream, &gateway, &key, ALLOWED).await.0, 200);

        let (status, body) = post(&upstream, &gateway, &key, OTHER).await;

        assert_eq!(status, 403);
        assert!(body.contains(FORBIDDEN), "{body}");
        // A provider that does not exist is not told apart.
        let none = post(&upstream, &gateway, &key, "/p/none/v1/messages").await;
        assert_eq!(none, (403, body));
    }
    assert_eq!(upstream.seen().len(), 2);
}

#[tokio::test]
async fn narrowing_a_project_takes_effect_at_the_next_request() {
    let (upstream, gateway) = setup().await;
    project(&gateway, "p", &["prov", "other"]).await;
    let key = gateway.key_in("p", "a", Some(&["prov", "other"])).await;
    assert_eq!(post(&upstream, &gateway, &key, OTHER).await.0, 200);

    let narrowed = gateway.store.edit_project("p", None, only(&["prov"]));
    narrowed.await.unwrap();

    let (status, body) = post(&upstream, &gateway, &key, OTHER).await;
    assert_eq!(status, 403);
    assert!(body.contains(FORBIDDEN), "{body}");
    assert_eq!(post(&upstream, &gateway, &key, ALLOWED).await.0, 200);
    let widened = gateway.store.edit_project("p", None, Some(Providers::All));
    widened.await.unwrap();
    assert_eq!(post(&upstream, &gateway, &key, OTHER).await.0, 200);
}

#[tokio::test]
async fn a_replaced_or_deleted_key_is_refused_at_the_next_request() {
    let (upstream, gateway) = setup().await;
    let (key, old) = gateway.store.create_key("a", None).await.unwrap();
    assert_eq!(post(&upstream, &gateway, &old, ALLOWED).await.0, 200);

    let new = gateway.store.replace_key(key.id).await.unwrap();

    assert_eq!(post(&upstream, &gateway, &old, ALLOWED).await.0, 401);
    assert_eq!(post(&upstream, &gateway, &new, ALLOWED).await.0, 200);
    gateway.store.delete_key(key.id).await.unwrap();
    assert_eq!(post(&upstream, &gateway, &new, ALLOWED).await.0, 401);
    assert_eq!(upstream.seen().len(), 2);
}

#[tokio::test]
async fn an_unreadable_project_limit_list_refuses() {
    let (upstream, gateway) = setup().await;
    let id = project(&gateway, "p", &["prov"]).await;
    let key = gateway.key_in("p", "a", None).await;

    for column in ["limits", "providers"] {
        let damage = format!("UPDATE projects SET {column} = 'garbage' WHERE id = {id}");
        gateway.db.execute(&damage, &damage).await;

        let (status, body) = post(&upstream, &gateway, &key, ALLOWED).await;

        assert_eq!(status, 500, "{column}: {body}");
        assert!(body.contains("gateway_internal"), "{column}: {body}");
        // So that each list is shown to refuse on its own.
        let repair = "UPDATE projects SET limits = NULL, providers = NULL";
        gateway.db.execute(repair, repair).await;
    }
    assert!(upstream.seen().is_empty());
}

#[tokio::test]
async fn two_keys_share_their_projects_limit() {
    let (upstream, gateway) = setup().await;
    shared(&gateway, "p", &["day:requests=5"]).await;
    let (_, a) = member(&gateway, "p", "a", &[]).await;
    let (_, b) = member(&gateway, "p", "b", &[]).await;

    for key in [&a, &a, &a, &b, &b] {
        assert_eq!(status(&gateway, key).await, 200);
    }

    assert_eq!(status(&gateway, &a).await, 429);
    assert_eq!(status(&gateway, &b).await, 429);
    assert_eq!(upstream.seen().len(), 5);
}

#[tokio::test]
async fn the_message_says_whose_limit_it_is() {
    let (_upstream, gateway) = setup().await;
    shared(&gateway, "hidden-name", &["day:requests=5"]).await;
    let (_, a) = member(&gateway, "hidden-name", "a", &["day:requests=2"]).await;
    let (_, b) = member(&gateway, "hidden-name", "b", &[]).await;
    assert_eq!(status(&gateway, &a).await, 200);
    assert_eq!(status(&gateway, &a).await, 200);

    let own = refused(&gateway, &a).await;
    for _ in 0..3 {
        assert_eq!(status(&gateway, &b).await, 200);
    }
    let projects = refused(&gateway, &b).await;

    let expected = limit_body("gateway key limit reached: day requests 2");
    assert_eq!(own, (TO_MIDNIGHT.to_string(), expected));
    let expected = limit_body("project limit reached: day requests 5");
    assert_eq!(projects, (TO_MIDNIGHT.to_string(), expected));
}

#[tokio::test]
async fn a_deleted_keys_use_still_counts() {
    let (_upstream, gateway) = setup().await;
    shared(&gateway, "p", &["day:requests=2"]).await;
    let (first, a) = member(&gateway, "p", "a", &[]).await;
    let (_, b) = member(&gateway, "p", "b", &[]).await;
    assert_eq!(status(&gateway, &a).await, 200);
    assert_eq!(status(&gateway, &b).await, 200);

    gateway.store.delete_key(first.id).await.unwrap();

    assert_eq!(status(&gateway, &b).await, 429);
}

#[tokio::test]
async fn a_moved_key_brings_its_use() {
    let (_upstream, gateway) = setup().await;
    shared(&gateway, "from", &["day:requests=4"]).await;
    shared(&gateway, "to", &["day:requests=3"]).await;
    let (moved, a) = member(&gateway, "from", "a", &[]).await;
    let (_, b) = member(&gateway, "from", "b", &[]).await;
    for key in [&a, &a, &a, &b] {
        assert_eq!(status(&gateway, key).await, 200);
    }
    assert_eq!(status(&gateway, &b).await, 429);
    // A row that still waited would count for the old project.
    assert!(gateway.store.flush(Duration::from_secs(10)).await);

    let change = KeyChange {
        project: Some("to".to_string()),
        ..KeyChange::default()
    };
    gateway.store.edit_key(moved.id, change).await.unwrap();

    let (_, body) = refused(&gateway, &a).await;
    assert_eq!(body, limit_body("project limit reached: day requests 3"));
    assert_eq!(status(&gateway, &b).await, 200);
}

#[tokio::test]
async fn a_replaced_key_keeps_its_use() {
    let (_upstream, gateway) = setup().await;
    shared(&gateway, "p", &["day:requests=2"]).await;
    let (key, old) = member(&gateway, "p", "a", &[]).await;
    assert_eq!(status(&gateway, &old).await, 200);
    assert_eq!(status(&gateway, &old).await, 200);

    let new = gateway.store.replace_key(key.id).await.unwrap();

    assert_eq!(status(&gateway, &new).await, 429);
}

#[tokio::test]
async fn back_to_back_requests_of_two_keys_stop_at_the_ceiling() {
    let (upstream, gateway) = setup().await;
    for round in 0..20 {
        let project = format!("p{round}");
        shared(&gateway, &project, &["day:requests=5"]).await;
        let (_, a) = member(&gateway, &project, &format!("a{round}"), &[]).await;
        let (_, b) = member(&gateway, &project, &format!("b{round}"), &[]).await;

        let mut got = Vec::new();
        for key in [&a, &b].into_iter().cycle().take(8) {
            got.push(status(&gateway, key).await);
        }

        assert_eq!(got, [200, 200, 200, 200, 200, 429, 429, 429], "{round}");
    }
    assert_eq!(upstream.seen().len(), 100);
}

#[tokio::test]
async fn tokens_and_cost_are_shared_too() {
    let (upstream, gateway) = setup().await;
    for _ in 0..4 {
        upstream.enqueue(Canned::new(200, &[], vec![WITH_USAGE.as_bytes().to_vec()]));
    }
    for (name, rule, message) in [
        ("tokens", "day:tokens=20", "day tokens 20"),
        ("cost", "month:cost=20", "month cost 20"),
    ] {
        shared(&gateway, name, &[rule]).await;
        let (_, a) = member(&gateway, name, &format!("{name}-a"), &[]).await;
        let (_, b) = member(&gateway, name, &format!("{name}-b"), &[]).await;
        assert_eq!(status(&gateway, &a).await, 200, "{name}");
        assert_eq!(status(&gateway, &b).await, 200, "{name}");

        let (_, body) = refused(&gateway, &a).await;

        let expected = format!("project limit reached: {message}");
        assert_eq!(body, limit_body(&expected));
    }
    assert_eq!(upstream.seen().len(), 4);
}
