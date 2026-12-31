use super::agreed;

#[test]
fn only_yes_agrees() {
    let cases = [
        ("y\n", true),
        ("YES\n", true),
        (" yes \r\n", true),
        ("\n", false),
        ("", false),
        ("n\n", false),
        ("yess\n", false),
    ];
    for (typed, agrees) in cases {
        let mut asked = Vec::new();

        let answer = agreed(typed.as_bytes(), &mut asked, "Delete it?").unwrap();

        assert_eq!(answer, agrees, "{typed:?}");
        assert!(asked.starts_with(b"Delete it? [y/N] "), "{typed:?}");
    }
}
