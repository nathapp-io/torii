use super::*;

#[test]
fn commas_are_taken_out_only_where_they_group_thousands() {
    let grouped = [
        ("1,000", "1000"),
        ("12,000", "12000"),
        ("1,234,567.5", "1234567.5"),
        ("1000", "1000"),
        ("1.5", "1.5"),
    ];
    for (typed, given) in grouped {
        assert_eq!(number(typed), given, "{typed}");
    }
    // As typed, for the function to refuse.
    for typed in [
        "1,5",
        "1,00",
        "1,0000",
        "1000,000",
        "0,500",
        ",500",
        "1,000,",
        "1,,000",
        "1.000,5",
        "1,000.0,0",
        ",",
        "ten,000",
    ] {
        assert_eq!(number(typed), typed);
    }
}
