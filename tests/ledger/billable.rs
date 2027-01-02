//! The mark on a row of a request a provider may bill for.

use std::time::Duration;

use crate::common::Canned;
use crate::rows::{only, rows, within_two_seconds};
use crate::{post, setup, start_request, stream};

#[tokio::test]
async fn a_speech_request_answered_ok_is_marked_billable() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(200, &[], vec![b"ID3".to_vec()]));

    assert_eq!(post(&gateway, &key, "/p/prov/v1/audio/speech").await, 200);

    let row = only(&gateway).await;
    assert_eq!(row.wire, "opaque");
    assert_eq!(row.status, 200);
    assert_eq!(row.billable, Some(true));
}

#[tokio::test]
async fn a_providers_error_reply_is_not_marked_billable() {
    for status in [400, 499] {
        let (upstream, gateway, key) = setup().await;
        upstream.enqueue(Canned::new(status, &[], vec![b"no".to_vec()]));

        assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, status);

        let row = only(&gateway).await;
        assert!(row.completed);
        assert_eq!(row.status, status);
        assert_eq!(row.billable, Some(false));
    }
}

#[tokio::test]
async fn a_request_the_caller_left_before_a_reply_is_marked_billable() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue_stalled(stream(&[crate::MESSAGE_START]), Duration::from_secs(30));
    let caller = start_request(&gateway, &key).await;
    within_two_seconds(async || !upstream.seen().is_empty()).await;

    drop(caller);

    within_two_seconds(async || !rows(&gateway).await.is_empty()).await;
    let row = only(&gateway).await;
    assert_eq!(row.status, 499);
    assert!(!row.completed);
    assert_eq!(row.billable, Some(true));
}

#[tokio::test]
async fn a_request_no_account_was_reached_for_is_not_marked_billable() {
    let gateway =
        crate::common::TestGateway::start("[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n")
            .await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;

    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 502);

    let row = only(&gateway).await;
    assert_eq!(row.status, 502);
    assert_eq!(row.account_id, None);
    assert_eq!(row.billable, Some(false));
}

/// A GET changes nothing the provider charges for.
#[tokio::test]
async fn a_listing_by_get_is_not_marked_billable() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(200, &[], vec![b"{}".to_vec()]));

    let reply = crate::client()
        .get(gateway.url("/p/prov/v1/models"))
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    reply.bytes().await.unwrap();

    let row = only(&gateway).await;
    assert_eq!(row.status, 200);
    assert_eq!(row.billable, Some(false));
}

/// Counting tokens costs nothing, so it is never billed.
#[tokio::test]
async fn counting_tokens_is_not_marked_billable() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(200, &[], vec![b"{}".to_vec()]));

    let path = "/p/prov/v1/messages/count_tokens";
    assert_eq!(post(&gateway, &key, path).await, 200);

    let row = only(&gateway).await;
    assert_eq!(row.status, 200);
    assert_eq!(row.billable, Some(false));
}
