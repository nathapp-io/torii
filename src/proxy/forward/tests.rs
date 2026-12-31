use axum::http::HeaderValue;

use super::*;

#[test]
fn ordinary_paths_are_returned_unchanged() {
    for path in [
        "v1/messages",
        "models",
        "v1/messages/",
        "v1beta/models/gemini:generateContent",
        "models/a%3Ab",
        "files/..a/b..",
        "v1/%E2%9C%93/%20",
    ] {
        assert_eq!(normalise_rest(path).as_deref(), Ok(path));
    }
}

#[test]
fn unsafe_or_ambiguous_paths_are_refused() {
    for path in [
        "..",
        "../x",
        "a/..",
        ".",
        "v1/messages/.",
        "%2e%2e/x",
        "%2E./x",
        ".%2e/x",
        "a%2f..%2fb",
        "models/a%2Fb",
        "v1%2fmessages",
        "/x",
        "a//b",
        "http:/evil",
        "http://evil.test/x",
        "a\\b",
        "a%5Cb",
        "a\tb",
        "a%0ab",
        "a%7f",
        "a%",
        "a%2",
        "a%+1",
        "a%g0",
        "v1/%6dessages",
        "v1/chat/%63ompletions",
        "%41",
        "%30",
        "%2D",
        "%5F",
        "%7e",
    ] {
        assert_eq!(normalise_rest(path), Err(BadPath), "{path}");
    }
}

#[test]
fn upstream_url_joins_base_rest_and_query() {
    let cases = [
        ("https://h.test", "models", None, "https://h.test/models"),
        ("https://h.test/", "models", None, "https://h.test/models"),
        (
            "https://h.test/zen/v1/",
            "chat/completions",
            Some("limit=5&after=a%2Fb"),
            "https://h.test/zen/v1/chat/completions?limit=5&after=a%2Fb",
        ),
        (
            "http://h.test:81/v1",
            "a%2Fb/",
            Some(""),
            "http://h.test:81/v1/a%2Fb/?",
        ),
        (
            "https://h.test/v1",
            "@evil.test",
            None,
            "https://h.test/v1/@evil.test",
        ),
    ];
    for (base, rest, query, expected) in cases {
        let base = Url::parse(base).unwrap();
        assert_eq!(upstream_url(&base, rest, query).as_str(), expected);
    }
}

fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for &(name, value) in pairs {
        map.append(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    map
}

const HOP: [(&str, &str); 10] = [
    ("connection", "keep-alive, X-One"),
    ("connection", "x-two"),
    ("keep-alive", "timeout=5"),
    ("proxy-authenticate", "Basic"),
    ("proxy-authorization", "Basic abc"),
    ("te", "trailers"),
    ("trailer", "x-sum"),
    ("transfer-encoding", "chunked"),
    ("upgrade", "h2c"),
    ("x-one", "1"),
];

#[test]
fn request_filter_removes_hop_by_hop_and_gateway_headers() {
    let mut map = headers(&HOP);
    map.extend(headers(&[
        ("x-two", "2"),
        ("host", "gateway"),
        ("content-length", "3"),
        ("authorization", "Bearer torii_a"),
        ("x-api-key", "torii_b"),
        ("x-goog-api-key", "torii_c"),
        ("x-torii-tag", "t"),
        ("content-type", "application/json"),
    ]));

    filter_request_headers(&mut map);

    assert_eq!(map, headers(&[("content-type", "application/json")]));
}

#[test]
fn removes_forwarding_headers_but_preserves_request_id() {
    let names = [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-port",
        "x-forwarded-proto",
        "x-real-ip",
        "x-client-ip",
        "x-cluster-client-ip",
        "true-client-ip",
        "cf-connecting-ip",
    ];
    let mut map = HeaderMap::new();
    for name in names {
        map.insert(
            HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_static("value"),
        );
    }
    map.insert("x-request-id", HeaderValue::from_static("request-1"));

    filter_request_headers(&mut map);

    assert_eq!(map.len(), 1);
    assert_eq!(map["x-request-id"], "request-1");
}

#[test]
fn response_filter_removes_hop_by_hop_only() {
    let kept = [
        ("content-length", "3"),
        ("x-api-key", "from-provider"),
        ("set-cookie", "a=1"),
        ("set-cookie", "b=2"),
    ];
    let mut map = headers(&HOP);
    map.extend(headers(&kept));

    filter_response_headers(&mut map);

    assert_eq!(map, headers(&kept));
}

/// Some servers cut a segment at its semicolon, and then go up.
#[test]
fn a_dot_segment_with_a_parameter_is_refused() {
    for raw in [
        "backend-api/codex/..;/x",
        "v1/audio/..;x=1/files",
        "v1/audio/..%3B/files",
        "v1/audio/.%3bx/files",
        "v1/audio/..;",
    ] {
        assert_eq!(normalise_rest(raw), Err(BadPath), "{raw}");
    }
    for raw in ["v1/a..;b/c", "v1/...;/c", "v1/a;b=1/c", "v1/.hidden"] {
        assert!(normalise_rest(raw).is_ok(), "{raw}");
    }
}
