//! Providers of which torii does not know what header they read the key from. A
//! good key is refused in the wrong one, or the wrong one is not looked at.

use super::*;

const MIRROR: &str = "test_path = \"models\"\ndisable_revoked = true\n";

/// What a request carried, by the header it was in.
fn sent(upstream: &FakeUpstream, from: usize) -> Vec<String> {
    let names = ["authorization", "x-api-key", "x-goog-api-key"];
    let seen = upstream.seen();
    seen[from..]
        .iter()
        .map(|one| {
            let of = |name: &&str| {
                one.values(name)
                    .first()
                    .map(|value| format!("{name}: {value}"))
            };
            names.iter().filter_map(of).collect::<Vec<_>>().join(", ")
        })
        .collect()
}

impl Setup {
    /// A round whose check gets these answers, all of which it asks for.
    async fn mirrored_round(&self, check: &[u16]) {
        let already = self.upstream.seen().len();
        self.answer(&[401, 200]);
        self.answer(check);
        assert_eq!(self.send().await, 200);
        self.seen(already + 2 + check.len()).await;
    }
}

#[tokio::test]
async fn a_key_that_works_in_one_header_is_good() {
    let s = setup(MIRROR, &["one", "two"]).await;
    let pool = &s.gateway.pool;

    // Refused as a bearer, and as `x-api-key` taken where a made-up one is not.
    s.mirrored_round(&[401, 200, 401]).await;

    until("no rest", async || pool.cooling_reason(1).is_none()).await;
    assert_eq!(pool.doubt(1), None);
    let made_up = "x-api-key: torii-made-up-key";
    let asked = ["authorization: Bearer sk-one", "x-api-key: sk-one", made_up];
    assert_eq!(sent(&s.upstream, 2), asked);
}

#[tokio::test]
async fn a_key_refused_in_every_header_is_refused() {
    let s = setup(MIRROR, &["one", "two"]).await;

    s.mirrored_round(&[401, 401, 401]).await;

    s.refused(1, 1).await;
    assert_eq!(sent(&s.upstream, 4), ["x-goog-api-key: sk-one"]);
}

/// The path answers without a key too, so the headers that the provider does
/// not read get a good answer whatever is in them.
#[tokio::test]
async fn a_header_that_is_not_read_does_not_hide_a_refused_key() {
    let s = setup(MIRROR, &["one", "two"]).await;
    for (count, later) in [(1, 300), (2, 600)] {
        s.mirrored_round(&[401, 200, 200, 200, 200, 200]).await;
        s.refused(1, count).await;
        s.gateway.clock.advance(seconds(later));
    }
    assert!(s.account(1).await.enabled);

    s.mirrored_round(&[401, 200, 200, 200, 200, 200]).await;

    s.disabled(1).await;
    // The last one asks whether the path is open to anybody.
    assert_eq!(sent(&s.upstream, 3 * 8 - 1), [""]);
}

/// Such a provider wants a key and does not look which one it is. The other
/// headers are then refused as if there were no key.
#[tokio::test]
async fn a_good_key_is_not_refused_where_any_will_do() {
    for without in [401, 403, 429, 500] {
        let s = setup(MIRROR, &["one", "two"]).await;
        for later in [300, 600, 1200, 2400] {
            s.mirrored_round(&[200, 200, 401, 401, without]).await;
            a_moment().await;
            assert_eq!(s.gateway.pool.doubt(1), None, "{without}");
            s.gateway.clock.advance(seconds(later));
        }
        assert!(s.account(1).await.enabled);
    }
}

#[tokio::test]
async fn a_good_key_works_where_the_path_is_open() {
    let s = setup(MIRROR, &["one", "two"]).await;
    let pool = &s.gateway.pool;

    s.mirrored_round(&[200, 401]).await;

    until("no rest", async || pool.cooling_reason(1).is_none()).await;
    assert_eq!(pool.doubt(1), None);
}

#[tokio::test]
async fn a_path_that_takes_any_key_says_nothing() {
    let s = setup(MIRROR, &["one", "two"]).await;

    s.mirrored_round(&[200; 6]).await;

    a_moment().await;
    assert_eq!(s.gateway.pool.doubt(1), None);
    let reason = s.gateway.pool.cooling_reason(1);
    assert_eq!(reason, Some(CoolingReason::Rejected));
}

/// Whether the header is read is not known then, so the key may be good.
#[tokio::test]
async fn a_made_up_key_without_a_clear_answer_says_nothing() {
    for unclear in [429, 500] {
        let s = setup(MIRROR, &["one", "two"]).await;

        s.mirrored_round(&[401, 200, unclear, 200, 200]).await;

        a_moment().await;
        assert_eq!(s.gateway.pool.doubt(1), None, "{unclear}");
    }
}
