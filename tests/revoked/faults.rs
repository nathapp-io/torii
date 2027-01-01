//! Refusals that have nothing to do with each other.

use super::*;

const DAY: u64 = 86_400;

/// The second account has no traffic that could clear it in between.
#[tokio::test]
async fn faults_on_different_days_disable_no_spare_account() {
    let s = setup(ON, &["one", "two"]).await;
    for _ in 0..4 {
        s.answer(&[401; 4]);
        assert_eq!(s.send().await, 401);
        // The count alone could still be that of the day before.
        let today = s.gateway.clock.now();
        for id in [1, 2] {
            until("a doubt of today", async || {
                let doubt = s.gateway.pool.doubt(id);
                doubt.is_some_and(|doubt| doubt.since == today && doubt.refused == 1)
            })
            .await;
        }
        // Over again: the first account serves.
        assert_eq!(s.send().await, 200);
        assert_eq!(s.secrets().pop().unwrap(), "sk-one");
        s.gateway.clock.advance(seconds(DAY));
    }

    a_moment().await;
    assert!(s.account(2).await.enabled);
}

/// A revoked key is tried again after rests of up to an hour.
#[tokio::test]
async fn refusals_an_hour_apart_still_add_up() {
    let s = setup(ON, &["one", "two"]).await;
    for count in 1..=2 {
        s.bad_round(count).await;
        s.gateway.clock.advance(seconds(3600));
    }
    s.answer(&[401, 200, 401]);
    assert_eq!(s.send().await, 200);

    s.disabled(1).await;
}

#[tokio::test]
async fn refusals_at_an_old_address_do_not_count_at_the_new_one() {
    let mut s = setup(ON, &["one", "two"]).await;
    s.bad_round(1).await;
    s.gateway.clock.advance(seconds(300));
    s.bad_round(2).await;
    s.gateway.clock.advance(seconds(600));
    s.upstream = FakeUpstream::start().await;
    let config = s.gateway.home.path().join("config.toml");
    std::fs::write(config, toml(s.upstream.addr, ON)).unwrap();
    s.gateway.gateway.reload().await.unwrap();

    s.bad_round(1).await;

    a_moment().await;
    assert!(s.account(1).await.enabled);
}

#[tokio::test]
async fn refusals_at_a_corrected_path_start_anew() {
    let s = setup(ON, &["one", "two"]).await;
    s.bad_round(1).await;
    s.gateway.clock.advance(seconds(300));
    s.bad_round(2).await;
    s.gateway.clock.advance(seconds(600));
    let config = s.gateway.home.path().join("config.toml");
    let corrected = ON.replace("\"models\"", "\"key\"");
    std::fs::write(config, toml(s.upstream.addr, &corrected)).unwrap();
    s.gateway.gateway.reload().await.unwrap();

    s.bad_round(1).await;

    a_moment().await;
    assert!(s.account(1).await.enabled);
}
