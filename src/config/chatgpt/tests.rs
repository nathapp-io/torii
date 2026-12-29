use crate::config::{AuthStyle, Config};

fn provider(body: &str) -> String {
    format!("[providers.p]\nbase_url = \"https://example.test\"\n{body}\n")
}

fn error_of(text: &str) -> String {
    Config::parse(text).unwrap_err().to_string()
}

#[test]
fn client_id_is_unset_by_default() {
    let config = Config::parse("").unwrap();

    assert_eq!(config.chatgpt.client_id, None);
}

#[test]
fn issuer_defaults_to_openai() {
    let config = Config::parse("").unwrap();

    assert_eq!(config.chatgpt.issuer.as_str(), "https://auth.openai.com/");
}

#[test]
fn the_auth_style_is_read_without_a_chatgpt_table() {
    let config = Config::parse(&provider("auth = \"chatgpt\"")).unwrap();

    assert_eq!(config.providers["p"].auth, AuthStyle::ChatGpt);
    assert_eq!(config.chatgpt.client_id, None);
}

#[test]
fn a_bad_client_id_is_refused_without_echoing_it() {
    let long = "z".repeat(129);
    for value in ["", &long, "zz zz"] {
        let text = format!("[chatgpt]\nclient_id = \"{value}\"");
        let error = error_of(&text);

        assert!(error.contains("chatgpt.client_id"), "{value:?}: {error}");
        assert!(!error.contains("zz"), "{value:?}: {error}");
    }
    for size in [1, 128] {
        let text = format!("[chatgpt]\nclient_id = \"{}\"", "z".repeat(size));

        assert!(Config::parse(&text).is_ok(), "{size}");
    }
}

#[test]
fn issuer_refuses_plain_http_to_a_remote_host() {
    let message = error_of("[chatgpt]\nissuer = \"http://issuer.example.test\"");

    assert!(message.contains("chatgpt.issuer"), "{message}");
    assert!(!message.contains("issuer.example.test"), "{message}");
    assert!(!message.contains("allow_insecure_http"), "{message}");
}

#[test]
fn issuer_accepts_plain_http_to_a_loopback_host() {
    let config = Config::parse("[chatgpt]\nissuer = \"http://127.0.0.1:9000\"").unwrap();

    assert_eq!(config.chatgpt.issuer.as_str(), "http://127.0.0.1:9000/");
}

#[test]
fn issuer_refuses_userinfo_query_and_fragment() {
    let cases = [
        "https://user@issuer.example.test",
        "https://user:pass@issuer.example.test",
        "https://issuer.example.test/?key=zz-hidden",
        "https://issuer.example.test/#zz-hidden",
    ];
    for value in cases {
        let text = format!("[chatgpt]\nissuer = \"{value}\"");
        let message = error_of(&text);

        assert!(message.contains("chatgpt.issuer"), "{value}: {message}");
        assert!(!message.contains("zz-hidden"), "{value}: {message}");
        assert!(
            !message.contains("issuer.example.test"),
            "{value}: {message}"
        );
    }
    for value in ["ftp://issuer.example.test", "not a url"] {
        let message = error_of(&format!("[chatgpt]\nissuer = \"{value}\""));

        assert!(message.contains("chatgpt.issuer"), "{value}: {message}");
        assert!(
            !message.contains("issuer.example.test"),
            "{value}: {message}"
        );
    }
}

#[test]
fn a_trailing_slash_in_the_issuer_makes_no_difference() {
    let plain = Config::parse("").unwrap().chatgpt.issuer;
    let slashed = Config::parse("[chatgpt]\nissuer = \"https://auth.openai.com/\"").unwrap();
    assert_eq!(plain, slashed.chatgpt.issuer);

    let base = Config::parse("[chatgpt]\nissuer = \"https://issuer.example.test/oauth\"").unwrap();
    let trailing =
        Config::parse("[chatgpt]\nissuer = \"https://issuer.example.test/oauth/\"").unwrap();
    assert_eq!(base.chatgpt.issuer, trailing.chatgpt.issuer);
}

#[test]
fn an_unknown_setting_is_refused() {
    let error = error_of("[chatgpt]\nclient = \"zz-hidden\"");

    assert!(error.contains("unknown field `client`"), "{error}");
    assert!(!error.contains("zz-hidden"), "{error}");
}
