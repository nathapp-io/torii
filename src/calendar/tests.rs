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

#[test]
fn a_date_and_its_day_lead_to_each_other() {
    for days in (0..60_000).step_by(7).chain([2_932_896]) {
        let (year, month, day) = date_from_days(days);
        assert_eq!(days_from_date(year, month, day), Some(days));
    }
    for (year, month, day) in [
        (2027, 2, 29),
        (2100, 2, 29),
        (2027, 4, 31),
        (2027, 0, 1),
        (2027, 13, 1),
        (2027, 1, 0),
        (2027, 1, 32),
        (1969, 12, 31),
    ] {
        assert_eq!(days_from_date(year, month, day), None);
    }
}
