//! Which requests get a row, and what it says when things go wrong.

use crate::common::{Canned, TestGateway, raw_request, raw_send};
use crate::rows::{only, rows};
use crate::{account_id, client, post, setup};

#[tokio::test]
async fn failover_writes_one_row_for_the_answering_account() {
    let (upstream, gateway, key) = setup().await;
    gateway.account("prov", "two", "sk-two").await;
    upstream.enqueue(Canned::new(429, &[], vec![]));

    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 200);

    let row = only(&gateway).await;
    assert_eq!(row.account_id, Some(account_id(&gateway, "two").await));
    assert_eq!(row.status, 200);
}

#[tokio::test]
async fn a_passed_on_upstream_error_writes_a_row() {
    for status in [400, 500] {
        let (upstream, gateway, key) = setup().await;
        // As often as a 500 is tried.
        for _ in 0..3 {
            upstream.enqueue(Canned::new(status, &[], vec![b"no".to_vec()]));
        }

        assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, status);

        let row = only(&gateway).await;
        assert_eq!(row.status, status);
        assert_eq!(row.account_id, Some(account_id(&gateway, "one").await));
        assert!(row.completed);
    }
}

#[tokio::test]
async fn failed_attempts_without_a_reply_write_a_row_with_no_account() {
    let gateway = TestGateway::start("[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n").await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;

    // The second finds the account resting and tries it all the same.
    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 502);
    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 502);

    let found = rows(&gateway).await;
    let statuses: Vec<u16> = found.iter().map(|row| row.status).collect();
    assert_eq!(statuses, [502, 502]);
    for row in found {
        assert_eq!(row.account_id, None);
        assert_eq!(row.cost_usd, None);
        assert!(!row.completed);
    }
}

#[tokio::test]
async fn gateway_refusals_write_no_row() {
    let (_upstream, gateway, key) = setup().await;
    let only_other = ["other".to_string()];
    let (_, restricted) = gateway
        .store
        .create_key("restricted", Some(&only_other))
        .await
        .unwrap();
    let base = &gateway.base;
    let good: &[(&str, &str)] = &[("x-api-key", &key)];

    let path = "/p/prov/v1/messages";
    let bad_key = [("x-api-key", "torii_wrong")];
    assert_eq!(raw_request(base, path, &bad_key).await.0, 401);
    let limited = [("x-api-key", restricted.as_str())];
    assert_eq!(raw_request(base, path, &limited).await.0, 403);
    assert_eq!(raw_request(base, "/p/nowhere/x", good).await.0, 404);
    let query = "/p/prov/x?key=torii_abc";
    assert_eq!(raw_request(base, query, good).await.0, 400);
    assert_eq!(raw_send(base, "TRACE", path, good).await.0, 405);

    assert!(rows(&gateway).await.is_empty());
}

#[tokio::test]
async fn a_tag_is_cut_to_64_characters_and_dropped_with_control_characters() {
    let (_upstream, gateway, key) = setup().await;
    let long = "a".repeat(63) + "éé";
    for tag in [long.as_str(), "tab\there"] {
        let value = reqwest::header::HeaderValue::from_bytes(tag.as_bytes()).unwrap();
        client()
            .get(gateway.url("/p/prov/models"))
            .header("x-api-key", &key)
            .header("x-torii-tag", value)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
    }

    let tags: Vec<Option<String>> = rows(&gateway)
        .await
        .into_iter()
        .map(|row| row.tag)
        .collect();

    assert_eq!(tags, [Some("a".repeat(63) + "é"), None]);
}

#[tokio::test]
async fn a_failed_ledger_write_does_not_affect_the_reply() {
    let (upstream, gateway, key) = setup().await;
    // A broken constraint on either database: an error about the row.
    gateway
        .db
        .execute(
            "CREATE TRIGGER refuse BEFORE INSERT ON ledger
             BEGIN SELECT RAISE(FAIL, 'refused'); END;",
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE check_violation; END $$;
             CREATE TRIGGER refuse BEFORE INSERT ON ledger
             FOR EACH ROW EXECUTE FUNCTION refuse();",
        )
        .await;
    upstream.enqueue(Canned::new(200, &[], vec![b"ok".to_vec()]));

    let reply = client()
        .get(gateway.url("/p/prov/models"))
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap();

    assert_eq!(reply.status(), 200);
    assert_eq!(reply.text().await.unwrap(), "ok");
    assert!(rows(&gateway).await.is_empty());
}
