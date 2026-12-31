use crate::config::{AlertsConfig, Config};

fn parse(table: &str) -> Result<AlertsConfig, String> {
    let config = Config::parse(&format!("[alerts]\n{table}\n"));
    config
        .map(|config| config.alerts)
        .map_err(|error| error.to_string())
}

#[test]
fn without_a_command_there_are_no_alerts() {
    let absent = Config::parse("").unwrap().alerts;
    assert_eq!(absent.command, None);
    assert_eq!(absent.limit_percent, 80);
    assert_eq!(parse("limit_percent = 50").unwrap().command, None);
}

#[test]
fn a_command_is_taken_with_its_arguments() {
    let alerts = parse("command = [\"/opt/tell\", \"--to\", \"me\"]\nlimit_percent = 99").unwrap();

    let expected = ["/opt/tell", "--to", "me"].map(String::from).to_vec();
    assert_eq!(alerts.command, Some(expected));
    assert_eq!(alerts.limit_percent, 99);
}

#[test]
fn what_cannot_be_run_is_refused_and_not_repeated() {
    for (table, setting) in [
        ("command = []", "alerts.command"),
        ("command = [\"\"]", "alerts.command"),
        ("command = [\"zz-tell\"]", "alerts.command"),
        ("command = [\"./zz-tell\"]", "alerts.command"),
        ("command = [\"/zz-tell\\u0000\"]", "alerts.command"),
        ("command = [\"/zz-tell\", \"a\\u0000\"]", "alerts.command"),
        ("limit_percent = 0", "alerts.limit_percent"),
        ("limit_percent = 100", "alerts.limit_percent"),
    ] {
        let error = parse(table).unwrap_err();

        assert!(error.contains(setting), "{table}: {error}");
        assert!(!error.contains("zz"), "{table}: {error}");
    }
    let error = parse("command = \"zz-tell --now\"").unwrap_err();
    assert!(!error.contains("zz"), "{error}");
}
