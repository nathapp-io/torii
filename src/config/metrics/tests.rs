use crate::config::Config;

fn listen(text: &str) -> Result<Option<String>, String> {
    let config = Config::parse(text).map_err(|error| error.to_string())?;
    Ok(config.metrics.map(|address| address.to_string()))
}

#[test]
fn it_is_off_without_the_table_and_on_loopback_with_it() {
    assert_eq!(listen(""), Ok(None));
    let default = Ok(Some("127.0.0.1:8062".to_string()));
    assert_eq!(listen("[metrics]"), default);
    let other = listen("[metrics]\nlisten = \"[::1]:9000\"");
    assert_eq!(other, Ok(Some("[::1]:9000".to_string())));
}

#[test]
fn another_address_needs_a_word_of_its_own() {
    for address in ["0.0.0.0:8062", "192.0.2.1:8062"] {
        let table = format!("[metrics]\nlisten = \"{address}\"");
        let error = listen(&table).unwrap_err();
        assert!(error.contains("allow_non_loopback"), "{error}");
        assert!(!error.contains(address), "{error}");
        let allowed = listen(&format!("{table}\nallow_non_loopback = true"));
        assert_eq!(allowed, Ok(Some(address.to_string())));
    }
}

#[test]
fn what_is_no_address_is_not_repeated() {
    let error = listen("[metrics]\nlisten = \"sk-marker\"").unwrap_err();
    assert!(!error.contains("sk-marker"), "{error}");
    assert!(error.contains("metrics.listen"), "{error}");
}

#[test]
fn a_port_that_is_in_use_by_torii_is_refused() {
    let gateway = "[metrics]\nlisten = \"127.0.0.1:8060\"";
    let ui = "[ui]\nenabled = true\n[metrics]\nlisten = \"127.0.0.1:8061\"";
    for text in [gateway, ui] {
        assert!(listen(text).unwrap_err().contains("another port"));
    }
    // While the UI is off its port is free.
    assert!(listen("[metrics]\nlisten = \"127.0.0.1:8061\"").is_ok());
    let any = "listen = \"127.0.0.1:0\"\n[metrics]\nlisten = \"127.0.0.1:0\"";
    assert!(listen(any).is_ok());
}
