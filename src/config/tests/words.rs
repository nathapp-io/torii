//! What is said of a setting of the wrong type.

use super::error_of;

/// In words, and without the value.
#[test]
fn a_wrong_type_is_said_plainly_with_its_line() {
    let number = "expected a whole number, not negative and not too large";
    for (table, says) in [
        ("[stop]\nwait_secs = -71", number),
        ("[stop]\nwait_secs = \"zz71\"", number),
        ("[load]\nparallel_per_key = -71", number),
        ("[load]\nparallel_per_key = 7100000000", number),
        ("[alerts]\nlimit_percent = 710", number),
        ("[alerts]\ncommand = \"zz71\"", "expected a list"),
        ("[ui]\nenabled = \"zz71\"", "expected true or false"),
        ("[ui]\nlisten = 71", "expected text in quotes"),
        ("\nstop = 71", "expected a table"),
    ] {
        let message = error_of(table);

        let whole = format!("invalid config: line 2: wrong type or value, {says}");
        assert_eq!(message, whole, "{table}");
    }
}
