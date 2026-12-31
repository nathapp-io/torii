use super::*;
use crate::config::Config;

fn read(toml: &str) -> Result<LedgerConfig, ConfigError> {
    Config::parse(toml).map(|config| config.ledger)
}

#[test]
fn everything_is_kept_until_the_file_says_otherwise() {
    assert_eq!(read("").unwrap().keep(), None);
    assert_eq!(read("[ledger]").unwrap().keep(), None);
}

#[test]
fn a_time_from_35_days_to_ten_years_is_taken() {
    for days in [35, 400, 3650] {
        let ledger = read(&format!("[ledger]\nkeep_days = {days}")).unwrap();

        assert_eq!(ledger.keep(), Some(Duration::from_secs(days * 86_400)));
    }
}

/// A shorter time would cut into the month that a limit counts.
#[test]
fn another_is_refused_by_name_and_not_repeated() {
    for days in ["34", "3651", "0", "-7", "\"zz\""] {
        let error = read(&format!("[ledger]\nkeep_days = {days}")).unwrap_err();
        let error = error.to_string();

        assert!(error.starts_with("invalid config: "), "{error}");
        assert!(!error.contains("3651") && !error.contains("zz"), "{error}");
    }
    let error = read("[ledger]\nkeep_days = 34").unwrap_err().to_string();
    assert_eq!(
        error,
        "invalid config: `ledger.keep_days` must be 35 to 3650"
    );
}
