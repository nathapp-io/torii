use std::time::{Duration, UNIX_EPOCH};

use super::*;

fn tokens(expires_at: i64) -> ChatGptTokens {
    ChatGptTokens {
        access_token: String::new(),
        refresh_token: String::new(),
        account_id: String::new(),
        expires_at,
        obtained_at: 0,
    }
}

#[test]
fn tokens_with_more_than_five_minutes_left_are_fresh() {
    let now = UNIX_EPOCH + Duration::from_secs(10_000);

    assert!(fresh(&tokens(10_000 + 301), now));
    assert!(!fresh(&tokens(10_000 + 300), now));
    assert!(!fresh(&tokens(5_000), now));
}

#[test]
fn a_gateway_waits_thirty_seconds_for_a_peer_and_for_a_write() {
    let thirty = Duration::from_secs(30);

    let waits = Refreshes::default().waits();

    assert_eq!((waits.peer, waits.write), (thirty, thirty));
}

#[tokio::test]
async fn settled_waits_for_a_refresh_that_asked_and_gives_up_at_its_limit() {
    let refreshes = Refreshes::default();
    assert!(refreshes.settled(Duration::from_millis(10)).await);

    let asking = refreshes.begin_asking().unwrap();
    assert!(!refreshes.settled(Duration::from_millis(50)).await);
    drop(asking);
    assert!(refreshes.settled(Duration::from_millis(10)).await);
}

#[tokio::test]
async fn no_refresh_begins_to_ask_once_the_stop_has_begun_and_one_before_is_waited_for() {
    let refreshes = Refreshes::default();
    let asking = refreshes.begin_asking().expect("not stopping yet");

    refreshes.stop();

    assert!(refreshes.begin_asking().is_none());
    assert!(!refreshes.settled(Duration::from_millis(50)).await);
    drop(asking);
    assert!(refreshes.settled(Duration::from_millis(10)).await);
}
