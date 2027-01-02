use crate::config::Config;

fn parse(value: &str) -> Result<Option<String>, String> {
    let text = format!(
        "[providers.prov]\nbase_url = \"https://example.test/api\"\ntest_path = \"{value}\"\n"
    );
    let config = Config::parse(&text).map_err(|error| error.to_string())?;
    Ok(config.providers["prov"].test_path.clone())
}

#[test]
fn a_path_is_taken_with_a_slash_before_it_or_without() {
    for value in ["v1/models", "/v1/models"] {
        assert_eq!(parse(value), Ok(Some("v1/models".to_string())));
    }
    let unset = "[providers.prov]\nbase_url = \"https://example.test\"\n";
    let unset = Config::parse(unset).unwrap();
    assert_eq!(unset.providers["prov"].test_path, None);
}

#[test]
fn one_that_leaves_the_base_url_or_is_no_path_is_refused_and_not_repeated() {
    for value in [
        "",
        "/",
        "../zz-value",
        "v1/../../zz-value",
        "//zz-value/x",
        "https://zz-value/x",
        "zz-value?key=1",
        "zz-value#x",
        "zz value",
        "zz-value/%2e%2e/x",
    ] {
        let error = parse(value).unwrap_err();

        assert!(error.contains("`test_path`"), "{value}: {error}");
        assert!(!error.contains("zz"), "{value}: {error}");
    }
}

fn revoked(more: &str) -> Result<bool, String> {
    let text = format!("[providers.prov]\nbase_url = \"https://example.test\"\n{more}");
    let config = Config::parse(&text).map_err(|error| error.to_string())?;
    Ok(config.providers["prov"].disable_revoked)
}

#[test]
fn disable_revoked_is_off_unless_set() {
    assert_eq!(revoked(""), Ok(false));
    assert_eq!(revoked("test_path = \"models\""), Ok(false));
    assert_eq!(revoked("disable_revoked = false"), Ok(false));
    let set = "test_path = \"models\"\ndisable_revoked = true";
    assert_eq!(revoked(set), Ok(true));
}

#[test]
fn disable_revoked_needs_a_path_and_a_key() {
    let no_key = "is for providers whose accounts have a key";
    for (more, reason) in [
        ("", "needs `test_path`"),
        ("auth = \"none\"\ntest_path = \"models\"\n", no_key),
        ("auth = \"chatgpt\"\n", no_key),
    ] {
        let error = revoked(&format!("{more}disable_revoked = true")).unwrap_err();

        let says = format!("invalid config: provider `prov`: `disable_revoked` {reason}");
        assert_eq!(error, says);
    }
}

#[test]
fn quota_path_is_a_path_like_the_other_and_needs_a_key() {
    let parse = |more: &str| {
        let text = format!("[providers.prov]\nbase_url = \"https://example.test\"\n{more}");
        let config = Config::parse(&text).map_err(|error| error.to_string())?;
        Ok(config.providers["prov"].quota_path.clone())
    };

    assert_eq!(parse(""), Ok(None));
    let set = Ok(Some("v1/usage".to_string()));
    assert_eq!(parse("quota_path = \"/v1/usage\""), set);
    for auth in ["none", "chatgpt"] {
        let more = format!("auth = \"{auth}\"\nquota_path = \"v1/usage\"");
        let error: String = parse(&more).unwrap_err();
        assert!(error.contains("`quota_path` is for providers whose accounts have a key"));
    }
    let error = parse("quota_path = \"../zz\"").unwrap_err();
    assert!(
        error.contains("`quota_path`") && !error.contains("zz"),
        "{error}"
    );
}
