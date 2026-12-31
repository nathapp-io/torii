use super::*;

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

fn key(pairs: &[(&'static str, &'static str)]) -> Option<(String, KeyHeader)> {
    extract_caller_key(&headers(pairs)).map(|found| (found.secret, found.header))
}

fn applied(style: AuthStyle, used: KeyHeader) -> HeaderMap {
    let mut map = HeaderMap::new();
    assert_eq!(apply_credential(&mut map, &style, used, "sk-real"), Ok(()));
    map
}

#[test]
fn only_text_in_the_form_of_a_key_is_one() {
    let random = "aZ0-_".repeat(9)[..43].to_string();
    let cases = [
        (format!("torii_{random}"), true),
        (format!("torii_{}", &random[..42]), false),
        (format!("torii_{random}a"), false),
        (format!("torii_{}+", &random[..42]), false),
        (format!("sk-{random}"), false),
        (random, false),
        (String::new(), false),
    ];
    for (text, is_key) in cases {
        assert_eq!(is_gateway_key(&text), is_key, "{text}");
    }
}

#[test]
fn both_chatgpt_credential_headers_are_sensitive() {
    let mut map = HeaderMap::new();
    apply_chatgpt(&mut map, "access", "account").unwrap();
    assert!(map[AUTHORIZATION].is_sensitive());
    assert!(map[CHATGPT_ACCOUNT_ID].is_sensitive());
}

#[test]
fn reads_key_from_each_header() {
    assert_eq!(
        key(&[("authorization", "Bearer torii_a")]),
        Some(("torii_a".to_string(), KeyHeader::Bearer))
    );
    assert_eq!(
        key(&[("x-api-key", "torii_b")]),
        Some(("torii_b".to_string(), KeyHeader::XApiKey))
    );
    assert_eq!(
        key(&[("x-goog-api-key", "torii_c")]),
        Some(("torii_c".to_string(), KeyHeader::XGoogApiKey))
    );
}

#[test]
fn prefers_a_torii_value_when_two_headers_are_present() {
    assert_eq!(
        key(&[
            ("authorization", "Bearer something-else"),
            ("x-api-key", "torii_k"),
        ]),
        Some(("torii_k".to_string(), KeyHeader::XApiKey))
    );
}

#[test]
fn falls_back_to_a_foreign_value_when_none_is_a_torii_key() {
    assert_eq!(
        key(&[
            ("x-api-key", "other-b"),
            ("authorization", "Bearer other-a")
        ]),
        Some(("other-a".to_string(), KeyHeader::Bearer))
    );
}

#[test]
fn bearer_scheme_is_case_insensitive_and_missing_key_is_none() {
    for value in ["bearer torii_a", "BEARER torii_a", "BeArEr   torii_a"] {
        assert_eq!(
            key(&[("authorization", value)]),
            Some(("torii_a".to_string(), KeyHeader::Bearer)),
            "{value}"
        );
    }
    assert_eq!(key(&[]), None);
    assert_eq!(key(&[("authorization", "Basic torii_a")]), None);
    assert_eq!(key(&[("authorization", "Bearer ")]), None);
    assert_eq!(key(&[("authorization", "torii_a")]), None);
    assert_eq!(key(&[("x-api-key", "")]), None);
}

#[test]
fn strip_removes_all_three_and_every_x_torii_header() {
    let mut map = headers(&[
        ("authorization", "Bearer torii_a"),
        ("x-api-key", "torii_b"),
        ("x-api-key", "torii_b2"),
        ("x-goog-api-key", "torii_c"),
        ("x-torii-tag", "one"),
        ("x-torii-other", "two"),
        ("content-type", "application/json"),
        ("x-toriix", "kept"),
    ]);
    map.insert(
        HeaderName::from_bytes(b"X-Torii-Upper").unwrap(),
        HeaderValue::from_static("three"),
    );

    strip_caller_headers(&mut map);

    assert_eq!(
        map,
        headers(&[("content-type", "application/json"), ("x-toriix", "kept")])
    );
}

#[test]
fn mirror_reuses_the_callers_header() {
    assert_eq!(
        applied(AuthStyle::Mirror, KeyHeader::XApiKey),
        headers(&[("x-api-key", "sk-real")])
    );
    assert_eq!(
        applied(AuthStyle::Mirror, KeyHeader::Bearer),
        headers(&[("authorization", "Bearer sk-real")])
    );
    assert_eq!(
        applied(AuthStyle::Mirror, KeyHeader::XGoogApiKey),
        headers(&[("x-goog-api-key", "sk-real")])
    );
}

#[test]
fn explicit_styles() {
    assert_eq!(
        applied(AuthStyle::Bearer, KeyHeader::XApiKey),
        headers(&[("authorization", "Bearer sk-real")])
    );
    assert_eq!(
        applied(AuthStyle::XApiKey, KeyHeader::Bearer),
        headers(&[("x-api-key", "sk-real")])
    );
    assert_eq!(
        applied(AuthStyle::Header("x-custom".to_string()), KeyHeader::Bearer),
        headers(&[("x-custom", "sk-real")])
    );
    assert!(applied(AuthStyle::None, KeyHeader::Bearer).is_empty());
}

#[test]
fn unusable_secret_is_an_error_and_leaves_headers_unchanged() {
    let styles = [
        AuthStyle::Mirror,
        AuthStyle::Bearer,
        AuthStyle::XApiKey,
        AuthStyle::Header("x-custom".to_string()),
    ];
    for style in styles {
        let before = headers(&[
            ("authorization", "kept-a"),
            ("x-api-key", "kept-b"),
            ("x-custom", "kept-c"),
        ]);
        let mut map = before.clone();
        assert_eq!(
            apply_credential(&mut map, &style, KeyHeader::Bearer, "sk\nbad"),
            Err(CredentialError::UnusableSecret),
            "{style:?}"
        );
        assert_eq!(map, before, "{style:?}");
    }
}

#[test]
fn chatgpt_style_takes_no_stored_secret() {
    let mut map = headers(&[("authorization", "kept")]);
    let before = map.clone();

    let applied = apply_credential(&mut map, &AuthStyle::ChatGpt, KeyHeader::Bearer, "sk-real");

    assert_eq!(applied, Err(CredentialError::ChatGptSignIn));
    assert_eq!(map, before);
}

#[test]
fn bad_header_name_is_an_error_and_adds_nothing() {
    let style = AuthStyle::Header("bad name".to_string());
    let mut map = HeaderMap::new();
    assert_eq!(
        apply_credential(&mut map, &style, KeyHeader::Bearer, "sk-real"),
        Err(CredentialError::BadHeaderName)
    );
    assert!(map.is_empty());
}

#[test]
fn error_text_never_contains_the_secret() {
    let cases = [
        (AuthStyle::Bearer, "sk-hidden\nbad"),
        (AuthStyle::Header("bad name".to_string()), "sk-hidden"),
    ];
    for (style, secret) in cases {
        let mut map = HeaderMap::new();
        let error = apply_credential(&mut map, &style, KeyHeader::Bearer, secret).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(!text.contains("sk-hidden"), "{text}");
    }
}

#[test]
fn credential_header_is_marked_sensitive() {
    let styles = [
        AuthStyle::Mirror,
        AuthStyle::Bearer,
        AuthStyle::XApiKey,
        AuthStyle::Header("x-custom".to_string()),
    ];
    for style in styles {
        let map = applied(style.clone(), KeyHeader::Bearer);
        assert_eq!(map.len(), 1, "{style:?}");
        assert!(map.values().all(HeaderValue::is_sensitive), "{style:?}");
    }
}
