use super::*;
use crate::wire::Wire;
use std::time::Duration;

mod words;

const SAMPLE: &str = r#"
listen = "127.0.0.1:8060"
[providers.opencode-go]
base_url = "https://example.test/zen/go/v1"
[providers.decision]
base_url = "http://127.0.0.1:8020"
wire = "opaque"
auth = "bearer"
[providers.openrouter]
base_url = "https://openrouter.test/api/v1"
auth = "header:x-custom-key"
idle_timeout_secs = 120
[providers.openrouter.prices."z-ai/glm"]
input = 0.5
output = 2.0
"#;

fn provider(body: &str) -> String {
    format!("[providers.p]\nbase_url = \"https://example.test\"\n{body}\n")
}

/// How many providers the file names.
fn configured(config: &Config) -> usize {
    config.providers.values().filter(|p| !p.built_in).count()
}

fn error_of(text: &str) -> String {
    Config::parse(text).unwrap_err().to_string()
}

#[test]
fn defaults() {
    let c = Config::parse(SAMPLE).unwrap();
    let p = &c.providers["opencode-go"];
    assert_eq!(p.id, "opencode-go");
    assert!(matches!(p.wire, WireSetting::Auto));
    assert!(matches!(p.auth, AuthStyle::Mirror));
    assert_eq!(p.idle_timeout_secs, 600);
    assert_eq!(c.listen.port(), 8060);
}

#[test]
fn explicit_values() {
    let c = Config::parse(SAMPLE).unwrap();
    assert!(matches!(
        c.providers["decision"].wire,
        WireSetting::Fixed(Wire::Opaque)
    ));
    assert!(matches!(c.providers["decision"].auth, AuthStyle::Bearer));
    assert!(matches!(&c.providers["openrouter"].auth, AuthStyle::Header(h) if h == "x-custom-key"));
    assert_eq!(c.providers["openrouter"].idle_timeout_secs, 120);
    let price = &c.providers["openrouter"].prices["z-ai/glm"];
    assert_eq!(
        (
            price.input,
            price.output,
            price.cache_read,
            price.cache_write
        ),
        (0.5, 2.0, 0.0, None)
    );
}

#[test]
fn every_wire_and_auth_spelling_is_accepted() {
    let wires = [
        ("auto", WireSetting::Auto),
        (
            "anthropic-messages",
            WireSetting::Fixed(Wire::AnthropicMessages),
        ),
        ("openai-chat", WireSetting::Fixed(Wire::OpenAiChat)),
        (
            "openai-responses",
            WireSetting::Fixed(Wire::OpenAiResponses),
        ),
        ("opaque", WireSetting::Fixed(Wire::Opaque)),
    ];
    for (text, expected) in wires {
        let c = Config::parse(&provider(&format!("wire = \"{text}\""))).unwrap();
        assert_eq!(c.providers["p"].wire, expected, "{text}");
    }
    let auths = [
        ("mirror", AuthStyle::Mirror),
        ("bearer", AuthStyle::Bearer),
        ("x-api-key", AuthStyle::XApiKey),
        ("none", AuthStyle::None),
    ];
    for (text, expected) in auths {
        let c = Config::parse(&provider(&format!("auth = \"{text}\""))).unwrap();
        assert_eq!(c.providers["p"].auth, expected, "{text}");
    }
}

#[test]
fn rejects_unknown_wire_and_auth() {
    assert!(error_of(&provider("wire = \"grpc\"")).contains("wire"));
    for bad in ["basic", "header:", "header:x custom"] {
        let message = error_of(&provider(&format!("auth = \"{bad}\"")));
        assert!(message.contains("auth"), "{bad}: {message}");
    }
}

#[test]
fn an_unknown_auth_value_lists_chatgpt_among_the_allowed() {
    let message = error_of(&provider("auth = \"basic\""));

    assert!(message.contains("chatgpt"), "{message}");
    assert!(!message.contains("basic"), "{message}");
}

#[test]
fn listen_defaults_to_loopback_8060() {
    let c = Config::parse(&provider("")).unwrap();
    assert_eq!(c.listen, "127.0.0.1:8060".parse().unwrap());
}

#[test]
fn rejects_invalid_listen_address() {
    let text = format!("listen = \"nowhere\"\n{}", provider(""));
    assert!(error_of(&text).contains("listen"));
}

#[test]
fn rejects_unknown_field() {
    let text = "[providers.p]\nbase_urI = \"https://example.test\"\n";
    assert!(error_of(text).contains("base_urI"));
    assert!(error_of("listne = \"127.0.0.1:1\"\n").contains("listne"));
    let price = provider("[providers.p.prices.m]\ninput = 1.0\noutput = 1.0\ncached = 1.0");
    assert!(error_of(&price).contains("cached"));
}

#[test]
fn rejects_bad_provider_id() {
    for id in ["a/b", "A B", "Upper", "-lead", ""] {
        let text = format!("[providers.\"{id}\"]\nbase_url = \"https://example.test\"\n");
        assert!(Config::parse(&text).is_err(), "accepted id {id:?}");
    }
}

#[test]
fn rejects_non_http_base_url_and_userinfo() {
    for url in [
        "ftp://x",
        "https://u:p@x",
        "https://u@x",
        "https://:p@x",
        "not a url",
    ] {
        let text = format!("[providers.p]\nbase_url = \"{url}\"\n");
        assert!(Config::parse(&text).is_err(), "accepted {url}");
    }
}

#[test]
fn rejects_secret_looking_keys() {
    let message = error_of(&provider("api_key = \"sk-very-secret\""));
    assert!(message.contains("api_key"), "{message}");
    assert!(!message.contains("sk-very-secret"), "{message}");
}

#[test]
fn errors_never_echo_config_values() {
    let cases = [
        provider("auth = \"sk-very-secret\""),
        provider("wire = \"sk-very-secret\""),
        "[providers.p]\nbase_url = \"https://u:sk-very-secret@x\"\n".to_string(),
        provider("api_key = \"sk-very-secret"),
        provider("idle_timeout_secs = \"sk-very-secret\""),
        provider("[providers.p.prices.m]\ninput = \"sk-very-secret\"\noutput = 1.0"),
        tiered("{ above_tokens = \"sk-very-secret\", input = 1.0, output = 1.0 }"),
        "providers = \"sk-very-secret\"\n".to_string(),
    ];
    for text in cases {
        let error = Config::parse(&text).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("sk-very-secret"), "{shown}");
    }
}

#[test]
fn load_reads_a_file_and_reports_a_missing_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, SAMPLE).unwrap();
    assert_eq!(configured(&Config::load(&path).unwrap()), 3);

    let error = Config::load(&dir.path().join("absent.toml")).unwrap_err();
    assert!(error.to_string().contains("absent.toml"));
}

#[test]
fn example_file_parses() {
    let c = Config::parse(include_str!("../../config.example.toml")).unwrap();
    assert_eq!(configured(&c), 3);
}

#[test]
fn base_url_with_a_query_or_fragment_is_refused() {
    for suffix in ["?key=sk-hidden", "?", "#sk-hidden"] {
        let text = format!("[providers.p]\nbase_url = \"https://example.test/v1{suffix}\"");
        let message = error_of(&text);
        assert!(message.contains("query or fragment"), "{message}");
        assert!(!message.contains("sk-hidden"), "{message}");
    }
}

#[test]
fn zero_idle_timeout_is_refused() {
    let message = error_of(&provider("idle_timeout_secs = 0"));
    assert!(message.contains("idle_timeout_secs"), "{message}");
}

#[test]
fn negative_and_non_finite_prices_are_refused() {
    for field in ["input", "output", "cache_read", "cache_write"] {
        for value in ["-1.0", "nan", "inf", "-inf"] {
            let prices: String = ["input", "output", "cache_read", "cache_write"]
                .iter()
                .map(|name| {
                    let value = if *name == field { value } else { "0.0" };
                    format!("{name} = {value}\n")
                })
                .collect();
            let text = provider(&format!("[providers.p.prices.m]\n{prices}"));
            let message = error_of(&text);
            assert!(message.contains("prices"), "{field} {value}: {message}");
        }
    }
}

#[test]
fn plain_http_is_accepted_only_to_a_loopback_host() {
    for url in [
        "http://127.0.0.1:8020",
        "http://127.9.8.7",
        "http://[::1]:8020",
        "http://localhost:8020/v1",
        "http://LOCALHOST",
        "https://zz-remote.test",
    ] {
        let text = format!("[providers.p]\nbase_url = \"{url}\"");
        assert!(Config::parse(&text).is_ok(), "{url}");
    }
    for url in [
        "http://zz-remote.test",
        "http://192.168.1.10:8020",
        "http://10.0.0.1",
        "http://[2001:db8::1]",
        "http://localhost.zz-remote.test",
        "http://0.0.0.0",
    ] {
        let text = format!("[providers.p]\nbase_url = \"{url}\"");
        let error = error_of(&text);
        assert!(error.contains("`base_url`"), "{error}");
        assert!(error.contains("allow_insecure_http"), "{error}");
        assert!(!error.contains("zz-remote"), "{error}");
        assert!(!error.contains("192.168"), "{error}");
    }
}

#[test]
fn allow_insecure_http_permits_a_remote_host() {
    let remote = "[providers.p]\nbase_url = \"http://zz-remote.test\"\n";

    let allowed = format!("{remote}allow_insecure_http = true");
    let refused = format!("{remote}allow_insecure_http = false");

    assert!(Config::parse(&allowed).is_ok());
    assert!(Config::parse(&refused).is_err());
}

#[test]
fn user_agent_is_optional_and_accepts_visible_ascii() {
    let absent = Config::parse(&provider("")).unwrap();
    assert!(absent.providers["p"].user_agent.is_none());

    for value in ["a", "tool/1.0 (x; y) ~!", &"a".repeat(128)] {
        let config = Config::parse(&provider(&format!("user_agent = \"{value}\""))).unwrap();
        let found = config.providers["p"].user_agent.as_ref().unwrap();
        assert_eq!(found, value);
    }
}

#[test]
fn a_bad_user_agent_is_refused_without_echoing_it() {
    let long = "z".repeat(129);
    let values = ["", &long, "zz\\nzz", "zz\\tzz", "zz\\u007fzz", "zz\u{e9}zz"];
    for value in values {
        let error = error_of(&provider(&format!("user_agent = \"{value}\"")));
        assert!(error.contains("`user_agent`"), "{error}");
        assert!(!error.contains("zz"), "{error}");
    }
    let wrong_type = error_of(&provider("user_agent = 918273"));
    assert!(!wrong_type.contains("918273"), "{wrong_type}");
}

/// A config whose only setting is `trusted_proxies`.
fn proxies(entries: &[&str]) -> Config {
    let listed: Vec<String> = entries.iter().map(|entry| format!("\"{entry}\"")).collect();
    Config::parse(&format!("trusted_proxies = [{}]", listed.join(", "))).unwrap()
}

#[test]
fn stopping_and_proxies_have_defaults_of_their_own() {
    let config = Config::parse("").unwrap();

    assert_eq!(config.stop.wait, Duration::from_secs(0));
    assert_eq!(config.stop.finish, Duration::from_secs(3));
    for address in ["127.0.0.1", "192.0.2.10", "::1", "2001:db8::1"] {
        let address = address.parse().unwrap();
        assert!(!config.trusted_proxies.contains(address), "{address}");
    }
}

#[test]
fn a_network_trusts_the_addresses_within_it() {
    let trusted = proxies(&["198.51.100.0/24"]).trusted_proxies;

    assert!(trusted.contains("198.51.100.7".parse().unwrap()));
    assert!(!trusted.contains("198.51.101.7".parse().unwrap()));
}

#[test]
fn an_ipv4_mapped_address_is_the_ipv4_address() {
    let plain = proxies(&["192.0.2.10"]).trusted_proxies;
    let mapped = proxies(&["::ffff:192.0.2.10"]).trusted_proxies;

    assert!(plain.contains("::ffff:192.0.2.10".parse().unwrap()));
    assert!(mapped.contains("192.0.2.10".parse().unwrap()));
}

#[test]
fn an_ipv6_network_trusts_the_addresses_within_it() {
    let trusted = proxies(&["2001:db8::/32"]).trusted_proxies;

    assert!(trusted.contains("2001:db8::1".parse().unwrap()));
    assert!(!trusted.contains("2001:db9::1".parse().unwrap()));
}

#[test]
fn a_stop_wait_beyond_an_hour_is_refused() {
    let message = error_of("[stop]\nwait_secs = 3601");

    assert!(message.contains("stop.wait_secs"), "{message}");
    assert!(!message.contains("3601"), "{message}");
    assert!(Config::parse("[stop]\nwait_secs = 3600").is_ok());
}

#[test]
fn a_stop_finish_outside_its_range_is_refused() {
    for value in ["0", "86401"] {
        let message = error_of(&format!("[stop]\nfinish_secs = {value}"));

        assert!(message.contains("stop.finish_secs"), "{value}: {message}");
    }
    for value in [1, 86400] {
        let text = format!("[stop]\nfinish_secs = {value}");

        assert!(Config::parse(&text).is_ok(), "{value}");
    }
}

#[test]
fn a_trusted_proxy_that_is_not_an_address_or_a_network_is_refused() {
    for entry in ["proxy.example.test", "192.0.2.10/33", "198.51.100.7/24"] {
        let message = error_of(&format!("trusted_proxies = [\"{entry}\"]"));

        assert!(message.contains("trusted_proxies"), "{entry}: {message}");
        assert!(!message.contains(entry), "{entry}: {message}");
    }
    for entry in ["192.0.2.10", "198.51.100.0/24", "2001:db8::/32", "::1"] {
        let text = format!("trusted_proxies = [\"{entry}\"]");

        assert!(Config::parse(&text).is_ok(), "{entry}");
    }
    let message = error_of("trusted_proxies = [\"192.0.2.10\", \"zz-hidden.test\"]");
    assert!(message.contains("trusted_proxies"), "{message}");
    assert!(!message.contains("zz-hidden"), "{message}");
}

#[test]
fn an_unknown_stop_setting_is_refused() {
    let error = error_of("[stop]\nfinish = 5");

    assert!(error.contains("unknown field `finish`"), "{error}");
}

#[test]
fn only_a_regular_file_of_at_most_a_megabyte_is_read() {
    let home = tempfile::TempDir::new().unwrap();
    let file = home.path().join("config.toml");
    let shown = |path: &Path| Config::load(path).unwrap_err().to_string();
    // A comment, so that it parses at any length.
    let mut text = "#".repeat(1 << 20);
    std::fs::write(&file, &text).unwrap();
    Config::load(&file).unwrap();
    let link = home.path().join("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    Config::load(&link).unwrap();

    text.push('#');
    std::fs::write(&file, &text).unwrap();
    let expected = format!("config file {} is larger than 1 MB", file.display());
    assert_eq!(shown(&file), expected);

    // No writer: opening it must not wait for one.
    let pipe = home.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    for path in [pipe.as_path(), home.path()] {
        let expected = format!("config file {} is not a regular file", path.display());
        assert_eq!(shown(path), expected);
    }
}

fn ui_error(text: &str) -> String {
    let error = error_of(text);
    error.strip_prefix("invalid config: ").unwrap().to_string()
}

#[test]
fn the_ui_is_off_by_default() {
    for text in ["", "[ui]\n"] {
        let ui = Config::parse(text).unwrap().ui;

        assert!(!ui.enabled, "{text}");
        assert_eq!(ui.listen.to_string(), "127.0.0.1:8061", "{text}");
    }
}

#[test]
fn the_ui_listens_on_loopback_only() {
    for address in ["127.0.0.1:9", "127.9.9.9:8061", "[::1]:8061"] {
        let ui = Config::parse(&format!("[ui]\nenabled = true\nlisten = \"{address}\""));

        assert_eq!(ui.unwrap().ui.listen.to_string(), address);
    }
    let expected = "`ui.listen` must be a loopback address such as 127.0.0.1:8061";
    for address in [
        "0.0.0.0:8061",
        "192.0.2.1:8061",
        "[::]:8061",
        "localhost:8061",
        "8061",
    ] {
        for enabled in [true, false] {
            let text = format!("[ui]\nenabled = {enabled}\nlisten = \"{address}\"");

            assert_eq!(ui_error(&text), expected, "{text}");
        }
    }
}

#[test]
fn allow_non_loopback_allows_only_wildcard_addresses() {
    let config =
        Config::parse("[ui]\nenabled = true\nlisten = \"0.0.0.0:8061\"\nallow_non_loopback = true")
            .unwrap();
    assert_eq!(config.ui.listen.to_string(), "0.0.0.0:8061");
    assert!(config.ui.allow_non_loopback);

    let refused = Config::parse("[ui]\nenabled = true\nlisten = \"0.0.0.0:8061\"")
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("`ui.listen` must be a loopback address"),
        "{refused}"
    );

    let refused = Config::parse(
        "[ui]\nenabled = true\nlisten = \"192.0.2.10:8061\"\nallow_non_loopback = true",
    )
    .unwrap_err()
    .to_string();
    assert!(
        refused.contains("`ui.listen` must be a loopback address"),
        "{refused}"
    );
}

#[test]
fn the_ui_and_the_gateway_use_different_ports() {
    let expected = "`ui.listen` and `listen` must use different ports";
    for text in [
        "[ui]\nenabled = true\nlisten = \"127.0.0.1:8060\"",
        "[ui]\nenabled = true\nlisten = \"[::1]:8060\"",
        "listen = \"0.0.0.0:8061\"\n[ui]\nenabled = true",
        "listen = \"127.0.0.1:8061\"\n[ui]\nenabled = true",
    ] {
        assert_eq!(ui_error(text), expected, "{text}");
    }
    let any_port = "listen = \"127.0.0.1:0\"\n[ui]\nenabled = true\nlisten = \"127.0.0.1:0\"";
    assert!(Config::parse(any_port).is_ok());
}

/// A gateway on the UI's port keeps starting while the UI is not turned on.
#[test]
fn a_ui_that_is_off_takes_no_port() {
    for text in [
        "listen = \"127.0.0.1:8061\"",
        "listen = \"127.0.0.1:8061\"\n[ui]\nenabled = false",
        "[ui]\nlisten = \"127.0.0.1:8060\"",
    ] {
        assert!(Config::parse(text).is_ok(), "{text}");
    }
}

#[test]
fn an_unknown_ui_setting_is_refused() {
    let error = error_of("[ui]\nport = 8061");

    assert!(error.contains("unknown field `port`"), "{error}");
}

fn tiered(tiers: &str) -> String {
    provider(&format!(
        "[providers.p.prices.m]\ninput = 1.0\noutput = 2.0\ntiers = [{tiers}]"
    ))
}

#[test]
fn a_price_may_have_tiers_for_long_prompts() {
    let text = tiered(
        "{ above_tokens = 272000, input = 2.0, output = 3.0, cache_read = 0.2 }, \
         { above_tokens = 100, input = 1.5, output = 2.5 }",
    );
    let config = Config::parse(&text).unwrap();

    let tiers = &config.providers["p"].prices["m"].tiers;
    assert_eq!(tiers.len(), 2);
    assert_eq!(tiers[0].above_tokens, 272_000);
    assert_eq!((tiers[0].input, tiers[0].output), (2.0, 3.0));
    assert_eq!(
        (tiers[0].cache_read, tiers[0].cache_write),
        (Some(0.2), None)
    );
    let plain = Config::parse(&provider(
        "[providers.p.prices.m]\ninput = 1.0\noutput = 2.0",
    ));
    assert!(plain.unwrap().providers["p"].prices["m"].tiers.is_empty());
}

#[test]
fn tiers_that_cannot_be_meant_are_refused() {
    let tier = |above: &str| format!("{{ above_tokens = {above}, input = 1.0, output = 1.0 }}");
    let twice = format!("{}, {}", tier("5"), tier("5"));
    let cases = [
        (tier("0"), "at least 1"),
        (twice, "different"),
        (tier("-5"), "wrong type or value"),
        ("{ input = 1.0, output = 1.0 }".to_string(), "above_tokens"),
        ("{ above_tokens = 5, input = 1.0 }".to_string(), "output"),
        (
            "{ above_tokens = 5, input = -1.0, output = 1.0 }".to_string(),
            "not negative",
        ),
        (
            "{ above_tokens = 5, input = 1.0, output = 1.0, tiers = [] }".to_string(),
            "tiers",
        ),
    ];
    for (tiers, reason) in cases {
        let message = error_of(&tiered(&tiers));
        assert!(message.contains(reason), "{tiers}: {message}");
    }
}

/// Tokens written to the cache are never cheaper than plain input for lack of a price.
#[test]
fn without_a_price_cache_writes_cost_what_input_does() {
    let text = tiered("{ above_tokens = 100, input = 3.0, output = 4.0 }");
    let config = Config::parse(&text).unwrap();
    let price = &config.providers["p"].prices["m"];
    assert_eq!(price.rates(100).cache_write, 1.0);
    assert_eq!(price.rates(101).cache_write, 3.0);
}

#[test]
fn cache_writes_that_are_free_stay_free_in_a_tier_that_does_not_name_them() {
    let text = provider(
        "[providers.p.prices.m]\ninput = 1.0\noutput = 2.0\ncache_write = 0.0\n\
         tiers = [{ above_tokens = 100, input = 3.0, output = 4.0 }]",
    );
    let config = Config::parse(&text).unwrap();
    let price = &config.providers["p"].prices["m"];
    assert_eq!(price.rates(100).cache_write, 0.0);
    assert_eq!(price.rates(101).cache_write, 0.0);
}

/// It would read as 0, so that a longer prompt cost less.
#[test]
fn a_tier_without_a_cache_price_the_model_has_is_refused() {
    for field in ["cache_read", "cache_write"] {
        let price = |tier: &str| {
            provider(&format!(
                "[providers.p.prices.m]\ninput = 1.0\noutput = 1.0\n{field} = 0.1\n\
                 tiers = [{{ above_tokens = 5, input = 2.0, output = 2.0{tier} }}]"
            ))
        };
        let message = error_of(&price(""));
        assert!(message.contains("cache prices"), "{field}: {message}");
        Config::parse(&price(&format!(", {field} = 0.0"))).unwrap();
    }
}

#[test]
fn allowed_paths_and_load_are_read_from_the_file() {
    let text = "[load]\nparallel_per_key = 8\n".to_string()
        + &provider("allow_paths = [\"inference\", \"POST v1/audio\"]");

    let config = Config::parse(&text).unwrap();

    assert_eq!(config.load.parallel_per_key, Some(8));
    let paths = &config.providers["p"].allow_paths;
    assert!(paths.allows(&axum::http::Method::POST, "v1/audio/speech"));
    assert!(!paths.allows(&axum::http::Method::GET, "v1/files"));
    assert!(config.providers["openai-codex"].allow_paths.is_every());
}

#[test]
fn a_bad_path_or_load_is_named_without_its_value() {
    let path = error_of(&provider("allow_paths = [\"v1/zz-marker?x\"]"));
    assert!(path.contains("provider `p`: `allow_paths`"), "{path}");
    assert!(!path.contains("zz-marker"), "{path}");
    let kind = error_of(&provider("allow_paths = \"zz-marker\""));
    assert!(!kind.contains("zz-marker"), "{kind}");
    let load = error_of("[load]\nparallel_per_key = 987654\n");
    assert!(load.contains("load.parallel_per_key"), "{load}");
    assert!(!load.contains("987654"), "{load}");
}
