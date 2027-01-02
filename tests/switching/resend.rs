//! When a request is sent again: to the same account after a clear failure, and
//! never when the provider may have done the work.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::net::TcpListener;
use torii::proxy::Retries;
use torii::{AppState, Gateway, build_app};

use crate::common::{Canned, Cell, FakeUpstream, TestGateway};
use crate::{
    account, call, client, gateway_to, hanging_upstream, reply, seconds, secrets, setup,
    setup_with, status, toml,
};

/// Serves the gateway once more, with another state, and returns where.
async fn serve(gateway: &TestGateway, state: AppState) -> String {
    let app = build_app(Gateway::new(state, gateway.live.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    format!("http://{address}/p/prov/v1/messages")
}

#[tokio::test]
async fn a_server_error_is_tried_twice_more_on_the_same_account() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(reply(500));
    upstream.enqueue(reply(503));

    assert_eq!(status(&gateway, &key).await, 200);

    assert_eq!(secrets(&upstream), ["sk-one"; 3]);
    let seen = upstream.seen();
    assert!(seen.iter().all(|one| one.body == b"{\"n\":  1}"));
    // It works, so it does not rest.
    let id = account(&gateway, "one").await.id;
    assert_eq!(gateway.pool.cooling_until(id), None);
}

/// Two more tries for the request, not for each account.
#[tokio::test]
async fn after_that_the_next_account_is_tried_once() {
    let (upstream, gateway, key) = setup().await;
    for n in ["1", "2", "3", "4"] {
        upstream.enqueue(Canned::new(500, &[("x-n", n)], vec![]));
    }

    let got = call(&gateway, &key).await;

    assert_eq!(got.status(), 500);
    assert_eq!(got.headers()["x-n"], "4");
    assert_eq!(secrets(&upstream), ["sk-one", "sk-one", "sk-one", "sk-two"]);
    let id = account(&gateway, "one").await.id;
    assert!(gateway.pool.cooling_until(id).is_some());
}

#[tokio::test]
async fn a_single_account_gets_over_a_short_trouble() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    upstream.enqueue(reply(502));

    assert_eq!(status(&gateway, &key).await, 200);

    assert_eq!(upstream.seen().len(), 2);
}

/// How long the provider asks for is what is waited, unless it is long.
#[tokio::test]
async fn a_short_retry_after_is_kept_to_and_a_long_one_means_the_next_account() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(503, &[("retry-after-ms", "700")], vec![]));
    let began = Instant::now();
    assert_eq!(status(&gateway, &key).await, 200);
    assert!(began.elapsed() >= Duration::from_millis(700));
    assert_eq!(secrets(&upstream), ["sk-one", "sk-one"]);

    upstream.enqueue(Canned::new(503, &[("retry-after", "60")], vec![]));
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream)[2..], ["sk-one", "sk-two"]);
}

#[tokio::test]
async fn a_quota_and_a_refused_key_mean_the_next_account_at_once() {
    for failure in [401, 402, 429] {
        let (upstream, gateway, key) = setup().await;
        upstream.enqueue(reply(failure));

        assert_eq!(status(&gateway, &key).await, 200, "{failure}");
        assert_eq!(secrets(&upstream), ["sk-one", "sk-two"], "{failure}");
    }
}

/// Nothing was sent, so nobody is billed twice.
#[tokio::test]
async fn a_provider_that_cannot_be_reached_is_tried_again() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let (gateway, key) = gateway_to(address).await;
    // One wait that is long enough for the provider to come back in it.
    let mut state = gateway.state.clone();
    state.retries = Retries([Duration::from_millis(500)].into());
    let url = serve(&gateway, state).await;
    let upstream = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        FakeUpstream::start_on(address).await
    };
    let request = client().post(url).header("x-api-key", &key).body("{}");

    let (got, upstream) = tokio::join!(request.send(), upstream);

    assert_eq!(got.unwrap().status(), 200);
    assert_eq!(secrets(&upstream), ["sk-one"]);
}

#[tokio::test]
async fn a_request_that_may_have_been_done_is_not_sent_again() {
    // The provider takes the request and hangs up.
    let (address, served) = hanging_upstream(&[None, Some(200)]).await;
    let (gateway, key) = gateway_to(address).await;
    let got = call(&gateway, &key).await;
    assert_eq!(got.status(), 502);
    // The SDKs of OpenAI and Anthropic would send it again themselves.
    assert_eq!(got.headers()["x-should-retry"], "false");
    let text = got.text().await.unwrap();
    assert!(text.contains("may have done the work"), "{text}");
    assert_eq!(served.load(Ordering::SeqCst), 1);
    // The account rests all the same, so the next request goes to the other.
    let id = account(&gateway, "one").await.id;
    assert!(gateway.pool.cooling_until(id).is_some());

    // It takes the request and says nothing.
    let (upstream, gateway, key) = setup_with("idle_timeout_secs = 1").await;
    upstream.enqueue_stalled(reply(200), seconds(30));
    assert_eq!(status(&gateway, &key).await, 502);
    assert_eq!(secrets(&upstream), ["sk-one"]);
}

/// The caller gets the failure, and would send the request again for it.
#[tokio::test]
async fn a_failure_before_a_silence_says_not_to_send_it_again() {
    // Then the silence is of the same account, or of the next one.
    for (first, sent_to) in [(500, ["sk-one", "sk-one"]), (429, ["sk-one", "sk-two"])] {
        let (upstream, gateway, key) = setup_with("idle_timeout_secs = 1").await;
        upstream.enqueue(Canned::new(
            first,
            &[("connection", "X-Should-Retry")],
            vec![],
        ));
        upstream.enqueue_stalled(reply(200), seconds(30));

        let got = call(&gateway, &key).await;

        assert_eq!(got.status(), first);
        assert_eq!(got.headers()["x-should-retry"], "false");
        assert_eq!(secrets(&upstream), sent_to);
    }
}

/// Nobody is billed for these.
#[tokio::test]
async fn what_costs_nothing_goes_to_the_next_account_after_a_silence() {
    let (upstream, gateway, key) = setup_with("idle_timeout_secs = 1").await;
    let counting = client().post(gateway.url("/p/prov/v1/messages/count_tokens"));
    let listing = client().get(gateway.url("/p/prov/v1/models"));
    for request in [counting.body("{}"), listing] {
        let before = upstream.seen().len();
        for name in ["one", "two"] {
            gateway.pool.clear(account(&gateway, name).await.id);
        }
        upstream.enqueue_stalled(reply(200), seconds(30));

        let got = request.header("x-api-key", &key).send().await.unwrap();

        assert_eq!(got.status(), 200);
        assert_eq!(secrets(&upstream)[before..], ["sk-one", "sk-two"]);
    }
}

#[tokio::test]
async fn an_account_disabled_during_the_wait_is_not_tried_again() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(500, &[("retry-after-ms", "1500")], vec![]));
    let id = account(&gateway, "one").await.id;
    let disabling = async {
        while upstream.seen().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let store = &gateway.store;
        store.set_account_enabled(id, false, None).await.unwrap();
    };

    let (got, ()) = tokio::join!(status(&gateway, &key), disabling);

    assert_eq!(got, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
}

#[test]
fn a_start_waits_one_second_and_then_two() {
    assert_eq!(*Retries::default().0, [seconds(1), seconds(2)]);
}

/// Else each new request would begin with the same account again.
#[tokio::test]
async fn an_account_rests_also_when_the_caller_leaves_during_the_wait() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(500, &[("retry-after", "9")], vec![]));
    let left = tokio::time::timeout(Duration::from_secs(1), status(&gateway, &key)).await;
    assert!(left.is_err(), "it did not wait");

    let id = account(&gateway, "one").await.id;
    let rests = async {
        while gateway.pool.cooling_until(id).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let rests = tokio::time::timeout(Duration::from_secs(10), rests).await;

    assert!(rests.is_ok(), "the account does not rest");
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
}

/// A key with `uncounted refuse` would be stopped for nothing.
#[tokio::test]
async fn a_caller_that_leaves_before_anything_was_sent_is_not_billed() {
    let (gateway, key) = gateway_to("127.0.0.1:1").await;
    let mut state = gateway.state.clone();
    state.retries = Retries([seconds(9)].into());
    let url = serve(&gateway, state).await;

    let request = client().post(url).header("x-api-key", &key).body("{}");
    let left = tokio::time::timeout(Duration::from_secs(1), request.send()).await;
    assert!(left.is_err(), "it did not wait");

    let stored = async {
        loop {
            let rows = gateway.db.rows("SELECT status, billable FROM ledger").await;
            if !rows.is_empty() {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let rows = tokio::time::timeout(Duration::from_secs(10), stored).await;
    assert_eq!(rows.unwrap(), [[Cell::Int(499), Cell::Int(0)]]);
}

#[tokio::test]
async fn a_secret_replaced_during_the_wait_is_the_one_sent() {
    let upstream = FakeUpstream::start().await;
    let gateway = TestGateway::start(&toml(upstream.addr, "")).await;
    gateway.account("prov", "one", "sk-one").await;
    let key = gateway.key("caller").await;
    upstream.enqueue(Canned::new(500, &[("retry-after-ms", "1500")], vec![]));
    let sealed = {
        let path = gateway.home.path().join("master.key");
        torii::secret::MasterKey::load_or_create(&path)
            .unwrap()
            .seal(b"sk-new")
    };
    let id = account(&gateway, "one").await.id;
    let replacing = async {
        while upstream.seen().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // As another instance does, which this one is not told of.
        let hex: String = sealed.iter().map(|byte| format!("{byte:02x}")).collect();
        let sqlite = format!("UPDATE accounts SET secret = x'{hex}' WHERE id = {id}");
        let postgres = format!("UPDATE accounts SET secret = '\\x{hex}' WHERE id = {id}");
        gateway.db.execute(&sqlite, &postgres).await;
    };

    let (got, ()) = tokio::join!(status(&gateway, &key), replacing);

    assert_eq!(got, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-new"]);
}

#[tokio::test]
async fn an_upstream_retry_refusal_stops_resends_and_account_switches() {
    for status in [429, 502] {
        let (upstream, gateway, key) = setup().await;
        upstream.enqueue(Canned::new(
            status,
            &[("x-should-retry", "false")],
            vec![b"original".to_vec()],
        ));

        let got = call(&gateway, &key).await;

        assert_eq!(secrets(&upstream), ["sk-one"], "{status}");
        assert_eq!(got.status(), status);
        assert_eq!(got.headers()["x-should-retry"], "false");
        assert_eq!(got.text().await.unwrap(), "original");
        let id = account(&gateway, "one").await.id;
        assert!(gateway.pool.cooling_until(id).is_some());
    }
}

#[tokio::test]
async fn a_connection_specific_retry_header_does_not_apply_to_the_gateway_request() {
    let (upstream, gateway, key) = setup().await;
    upstream.enqueue(Canned::new(
        429,
        &[
            ("connection", "X-Should-Retry"),
            ("x-should-retry", "false"),
        ],
        vec![],
    ));
    assert_eq!(status(&gateway, &key).await, 200);
    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
}
