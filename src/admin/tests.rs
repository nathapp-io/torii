use axum::http::StatusCode;

use super::ApiError;
use crate::store::StoreError;

mod leaving;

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
    for error in [StoreError::MasterKeyChanged, StoreError::NoSecret] {
        let message = error.to_string();

        let error = ApiError::from(error);

        assert_eq!(error.status, StatusCode::CONFLICT, "{message}");
        assert_eq!(error.message, message);
    }
}
