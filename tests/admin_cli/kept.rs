//! `torii usage` for a time that is no longer all there.

use crate::common::TestGateway;
use crate::support::*;

#[tokio::test]
async fn usage_says_when_it_goes_back_further_than_usage_is_kept() {
    let kept = TestGateway::start("[ledger]\nkeep_days = 40\n").await;

    for since in ["41d", "984h"] {
        let told = ok(&kept, &["usage", "--since", since]).await;
        assert!(told.stderr.contains("kept for 40 days"), "{}", told.stderr);
        assert_eq!(told.stdout, "there is no usage in that time\n");
    }
    let within = ok(&kept, &["usage", "--since", "40d"]).await;
    assert_eq!(within.stderr, "");
    let all = TestGateway::start("").await;
    let all = ok(&all, &["usage", "--since", "3660d"]).await;
    assert_eq!(all.stderr, "");
}
