use axum::http::StatusCode;

use super::{ApiError, UsageRow};
use crate::store::{AccountKind, StoreError};

mod leaving;
mod uncounted;

#[test]
fn a_report_that_ran_out_of_time_is_not_called_unreachable() {
    let error = ApiError::from(StoreError::ReportTimedOut);

    assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(error.message, StoreError::ReportTimedOut.to_string());
    assert!(error.message.contains("--since"), "{}", error.message);
}

#[test]
fn a_report_that_got_no_turn_is_told_to_come_back() {
    let error = ApiError::from(StoreError::ReportsBusy);

    assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        error.message,
        "other reports are still running; try again later"
    );
}

#[test]
fn a_secret_that_cannot_be_stored_or_used_is_a_conflict() {
    for error in [
        StoreError::MasterKeyChanged,
        StoreError::NoSecret(AccountKind::ApiKey),
        StoreError::NoSecret(AccountKind::ChatGpt),
    ] {
        let message = error.to_string();

        let error = ApiError::from(error);

        assert_eq!(error.status, StatusCode::CONFLICT, "{message}");
        assert_eq!(error.message, message);
    }
}

/// A newer command may ask a gateway that is older than it.
#[test]
fn an_older_answer_still_reads() {
    let answer = r#"{"group":"ci","requests":2,"tokens":20,"cost_usd":0.5,"unknown_usage":0}"#;

    let row: UsageRow = serde_json::from_str(answer).unwrap();

    assert_eq!((row.counted, row.unpriced), (0, 0));
}
