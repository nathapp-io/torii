use std::time::UNIX_EPOCH;

use super::*;

/// 2027-01-15, 08:00 UTC.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

#[test]
fn an_expiry_is_a_number_of_days_or_a_date() {
    let after = |seconds| now() + Duration::from_secs(seconds);
    let cases = [
        ("1d", after(86_400)),
        ("3650d", after(3650 * 86_400)),
        ("2027-01-16", after(16 * 3600)),
        ("2028-02-29", after(16 * 3600 + 409 * 86_400)),
    ];
    for (text, at) in cases {
        assert_eq!(expiry(text, now()).ok(), Some(at), "{text}");
    }
}

#[test]
fn an_expiry_that_is_no_time_to_come_is_refused_and_not_repeated() {
    for text in [
        "",
        "d",
        "0d",
        "3651d",
        "-1d",
        "+1d",
        "1.5d",
        "1h",
        "soon",
        "2027-01-15",
        "2026-12-31",
        "2027-02-29",
        "2027-13-01",
        "2027-00-01",
        "2027-1-16",
        "2027-01-16T00:00:00Z",
        "9999-99-99",
        "99999999999999999999d",
        "é027-01-16",
    ] {
        let error = expiry(text, now())
            .err()
            .unwrap_or_else(|| panic!("{text}"));

        let said = error.message();
        assert!(said.starts_with("`expires` must be"), "{said}");
        assert!(text.len() < 4 || !said.contains(text), "{said}");
    }
}
