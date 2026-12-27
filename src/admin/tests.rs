use axum::http::StatusCode;

use super::ApiError;
use crate::store::StoreError;

#[test]
fn a_report_that_ran_out_of_time_is_not_called_unreachable() {
    let error = ApiError::from(StoreError::ReportTimedOut);

    assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(error.message, StoreError::ReportTimedOut.to_string());
    assert!(error.message.contains("--since"), "{}", error.message);
}
