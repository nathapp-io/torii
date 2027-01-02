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

#[test]
fn a_timestamp_is_read_as_it_is_written() {
    for seconds in [0, 951_868_799, 1_800_000_000] {
        let time = UNIX_EPOCH + Duration::from_secs(seconds);
        assert_eq!(parse_rfc3339(&rfc3339(time)), Some(time));
    }
    let time = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    assert_eq!(parse_rfc3339("2027-01-15T08:00:00.123Z"), Some(time));
    for text in [
        "",
        "2027-01-15",
        "2027-01-15T08:00:00",
        "2027-01-15T08:00:00+01:00",
        "2027-02-30T08:00:00Z",
        "2027-01-15T24:00:00Z",
        "2027-01-15T08:60:00Z",
        "2027-01-15T08:00Z",
        "2027-01-15T08:00:00.Z",
        "2027-1-15T08:00:00Z",
        "2027-01-15T+8:00:00Z",
        "1969-01-15T08:00:00Z",
    ] {
        assert_eq!(parse_rfc3339(text), None, "{text}");
    }
}

#[test]
fn a_short_time_is_the_clock_today_and_the_date_on_another_day() {
    let now = "2027-01-15T08:00:00Z";
    assert_eq!(short("2027-01-15T13:05:59Z", now), "13:05");
    assert_eq!(short("2027-01-16T00:00:00Z", now), "16 Jan");
    assert_eq!(short("2027-12-04T00:00:00Z", now), "4 Dec");
    assert_eq!(short("soon", now), "soon");
}
