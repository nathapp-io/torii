use std::time::{Duration, UNIX_EPOCH};

use super::*;

#[test]
fn formats_epoch() {
    assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
}

#[test]
fn formats_leap_day() {
    assert_eq!(
        rfc3339(UNIX_EPOCH + Duration::from_secs(951_868_799)),
        "2000-02-29T23:59:59Z"
    );
}

#[test]
fn formats_end_of_2024() {
    assert_eq!(
        rfc3339(UNIX_EPOCH + Duration::from_secs(1_735_689_599)),
        "2024-12-31T23:59:59Z"
    );
}

#[test]
fn skips_non_leap_century() {
    assert_eq!(
        rfc3339(UNIX_EPOCH + Duration::from_secs(4_107_542_400)),
        "2100-03-01T00:00:00Z"
    );
}

#[test]
fn drops_fractional_seconds() {
    assert_eq!(
        rfc3339(UNIX_EPOCH + Duration::from_millis(1_798_624_805_999)),
        "2026-12-30T10:00:05Z"
    );
}

#[test]
fn clamps_pre_epoch_time() {
    assert_eq!(
        rfc3339(UNIX_EPOCH - Duration::from_secs(1)),
        "1970-01-01T00:00:00Z"
    );
}
