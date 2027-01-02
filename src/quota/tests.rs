use super::*;

/// 2027-01-15, 08:00:00 UTC.
const NOW: u64 = 1_800_000_000;

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn now() -> SystemTime {
    at(NOW)
}

fn known(limits: &[Limit]) -> Vec<(&str, f64, u64)> {
    let seconds = |time: SystemTime| time.duration_since(now()).unwrap().as_secs();
    limits
        .iter()
        .map(|one| (one.name.as_str(), one.percent, seconds(one.resets.unwrap())))
        .collect()
}

fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        headers.insert(*name, value.parse().unwrap());
    }
    headers
}

#[test]
fn opencodes_reply_is_read() {
    let body = br#"{"usage":{
        "monthly":{"status":"ok","percent":50,"resetsAt":"2027-02-01T00:00:00.000Z"},
        "weekly":{"status":"rate-limited","percent":100,"resetsAt":"2027-01-18T00:00:00.000Z"},
        "rolling":{"status":"ok","percent":30,"resetsAt":"2027-01-15T13:00:00.000Z"},
        "yearly":{"status":"ok","percent":1,"resetsAt":"2027-02-01T00:00:00.000Z"}}}"#;

    let limits = opencode(body, now()).unwrap();

    let expected = [
        ("5h", 30.0, 5 * 3600),
        ("week", 100.0, 64 * 3600),
        ("month", 50.0, 400 * 3600),
    ];
    assert_eq!(known(&limits), expected);
    assert!(limits.iter().all(|one| one.seen == now()));
}

#[test]
fn what_makes_no_sense_in_opencodes_reply_is_left_out() {
    let later = "\"2027-01-15T13:00:00Z\"";
    for (percent, resets) in [
        ("-1", later),
        ("\"30\"", later),
        ("null", later),
        ("30", "\"2027-01-15T08:00:00Z\""),
        ("30", "\"9999-01-15T08:00:00Z\""),
        ("30", "\"soon\""),
        ("30", "1800018000"),
    ] {
        let body = format!(
            r#"{{"usage":{{"rolling":{{"percent":{percent},"resetsAt":{resets}}},
                "weekly":{{"percent":140,"resetsAt":{later}}},"monthly":7}}}}"#
        );
        let limits = opencode(body.as_bytes(), now()).unwrap();
        assert_eq!(
            known(&limits),
            [("week", 100.0, 5 * 3600)],
            "{percent} {resets}"
        );
    }
    for body in ["", "[]", "{}", "{\"usage\":3}", "<html>"] {
        assert_eq!(opencode(body.as_bytes(), now()), None, "{body}");
    }
}

#[test]
fn codexs_limits_go_by_their_length_whichever_comes_first() {
    let (soon, late) = ((NOW + 60).to_string(), (NOW + 9000).to_string());
    let five = [("used-percent", "12.5"), ("window-minutes", "300")];
    let week = [("used-percent", "40"), ("window-minutes", "10080")];
    for (first, second) in [("primary", "secondary"), ("secondary", "primary")] {
        let mut headers = HeaderMap::new();
        for (which, values, resets) in [(first, five, &soon), (second, week, &late)] {
            for (what, value) in values.into_iter().chain([("reset-at", resets.as_str())]) {
                let name = format!("x-codex-{which}-{what}");
                let name: axum::http::HeaderName = name.parse().unwrap();
                headers.insert(name, value.parse().unwrap());
            }
        }

        let limits = codex(&headers, now());

        assert_eq!(known(&limits), [("5h", 12.5, 60), ("week", 40.0, 9000)]);
    }
}

#[test]
fn headers_that_make_no_sense_give_nothing() {
    let later = (NOW + 60).to_string();
    for (percent, minutes, resets) in [
        ("NaN", "300", later.as_str()),
        ("inf", "300", &later),
        ("-3", "300", &later),
        ("", "300", &later),
        ("5", "0", &later),
        ("5", "-300", &later),
        ("5", "300", "1800000000"),
        ("5", "300", "18446744073709551615"),
        ("5", "300", "later"),
    ] {
        let headers = headers(&[
            ("x-codex-primary-used-percent", percent),
            ("x-codex-primary-window-minutes", minutes),
            ("x-codex-primary-reset-at", resets),
        ]);
        let limits = codex(&headers, now());
        assert!(limits.is_empty(), "{percent} {minutes} {resets}");
    }
    let no_length = headers(&[
        ("x-codex-primary-used-percent", "5"),
        ("x-codex-primary-reset-at", &later),
    ]);
    assert!(codex(&no_length, now()).is_empty());
    assert!(codex(&HeaderMap::new(), now()).is_empty());
}

#[test]
fn a_limit_is_named_by_its_length() {
    for (minutes, expected) in [
        (300, "5h"),
        (10_080, "week"),
        (43_200, "month"),
        (4_320, "3d"),
        (1_440, "1d"),
        (90, "90min"),
    ] {
        assert_eq!(name(minutes).as_deref(), Some(expected));
    }
    assert_eq!(name(0), None);
}

#[test]
fn the_words_round_down_and_say_when() {
    let limit = |name: &str, percent, hours: u64| {
        QuotaInfo::from(Limit {
            name: name.to_string(),
            percent,
            resets: Some(at(NOW + hours * 3600)),
            seen: now(),
        })
    };
    let quota = [limit("5h", 99.9, 5), limit("week", 82.0, 64)];
    let now = rfc3339(now());

    assert_eq!(words(&quota, &now), "5h 99% (13:00), week 82% (18 Jan)");
    assert_eq!(words(&[], &now), "-");
}

fn budget(limit: &str, spend: &str, interval: &str, resets: &str) -> String {
    format!(
        r#"{{"scope":"member","limit_usd":{limit},"spend_usd":{spend},"remaining_usd":1,
            "reset_interval":{interval},"resets_at":{resets}}}"#
    )
}

fn key(budgets: &[String]) -> Vec<u8> {
    let budgets = budgets.join(",");
    format!(r#"{{"data":{{"label":"x","limit":null,"usage":25.5,"budgets":[{budgets}]}}}}"#).into()
}

const SOON: &str = "\"2027-01-16T00:00:00.000Z\"";

#[test]
fn openrouters_budgets_are_read_and_the_fullest_of_each_length_counts() {
    let budgets = [
        budget("100", "93.5", "null", "null"),
        budget("50", "10", "\"weekly\"", "\"2027-01-18T00:00:00.000Z\""),
        budget("20", "15", "\"weekly\"", "\"2027-01-18T00:00:00.000Z\""),
        budget("500", "50", "\"weekly\"", "\"2027-01-18T00:00:00.000Z\""),
        budget("10", "0", "\"daily\"", SOON),
    ];

    let limits = answer(&key(&budgets), now()).unwrap();

    assert_eq!(
        known(&limits[..2]),
        [("day", 0.0, 57_600), ("week", 75.0, 64 * 3600)]
    );
    assert_eq!(
        (limits[2].name.as_str(), limits[2].percent),
        ("total", 93.5)
    );
    assert_eq!((limits[2].resets, limits.len()), (None, 3));
    let quota: Vec<QuotaInfo> = limits.into_iter().map(Into::into).collect();
    let now = rfc3339(now());
    assert_eq!(
        words(&quota, &now),
        "day 0% (16 Jan), week 75% (18 Jan), total 93%"
    );
}

#[test]
fn a_budget_that_is_spent_or_of_nothing_is_full() {
    for (limit, spend) in [("10", "10"), ("10", "12.5"), ("0", "0")] {
        let body = key(&[budget(limit, spend, "\"daily\"", SOON)]);
        let limits = answer(&body, now()).unwrap();
        assert_eq!(known(&limits), [("day", 100.0, 57_600)], "{limit} {spend}");
    }
}

#[test]
fn a_key_without_budgets_has_no_limits_and_another_reply_is_not_understood() {
    assert_eq!(answer(&key(&[]), now()), Some(vec![]));
    for (limit, spend, interval, resets) in [
        ("-1", "0", "\"daily\"", SOON),
        ("null", "0", "\"daily\"", SOON),
        ("10", "null", "\"daily\"", SOON),
        ("10", "1", "\"hourly\"", SOON),
        ("10", "1", "\"daily\"", "null"),
        ("10", "1", "\"daily\"", "\"2027-01-15T08:00:00Z\""),
    ] {
        let body = key(&[budget(limit, spend, interval, resets)]);
        assert_eq!(
            answer(&body, now()),
            None,
            "{limit} {spend} {interval} {resets}"
        );
    }
    for body in ["{\"data\":{}}", "{\"data\":[]}", "{\"usage\":{}}", "{}"] {
        assert_eq!(answer(body.as_bytes(), now()), None, "{body}");
    }
}
