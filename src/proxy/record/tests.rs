//! Which requests a provider may bill for.

use axum::http::Method;

use super::may_bill;

#[test]
fn a_message_by_post_may_be_billed() {
    assert!(may_bill(&Method::POST, "v1/messages"));
}

#[test]
fn a_listing_by_get_may_not_be_billed() {
    assert!(!may_bill(&Method::GET, "v1/models"));
}

#[test]
fn counting_tokens_may_not_be_billed() {
    assert!(!may_bill(&Method::POST, "v1/messages/count_tokens/"));
}

#[test]
fn counting_input_tokens_may_not_be_billed() {
    assert!(!may_bill(&Method::POST, "v1/responses/input_tokens"));
}

#[test]
fn a_gemini_count_may_not_be_billed() {
    assert!(!may_bill(&Method::POST, "v1beta/models/x:countTokens"));
}

/// The exclusions are on that one segment, not on the whole path.
#[test]
fn a_path_that_names_no_excluded_segment_may_be_billed() {
    assert!(may_bill(&Method::POST, "v1/messages/count_tokens/x"));
    assert!(may_bill(&Method::POST, "v1/audio/speech"));
    assert!(may_bill(&Method::POST, "v1beta/models/x:generateContent"));
}
