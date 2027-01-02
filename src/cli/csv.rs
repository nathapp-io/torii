//! Comma-separated values, for a spreadsheet.

/// One line. A cell that is text is written so that no program takes it for
/// more than one cell, for more than one line, or for a formula: a caller
/// chooses a tag and a provider the name of a model.
pub(super) fn line(text: &[&str], numbers: &[String]) -> String {
    let cells = text.iter().map(|cell| cell_of(cell));
    let cells: Vec<String> = cells.chain(numbers.iter().cloned()).collect();
    format!("{}\n", cells.join(","))
}

fn cell_of(text: &str) -> String {
    let clean = text.replace(char::is_control, "?");
    // `-` alone is the name of the requests without a value.
    let guarded = match clean.as_str() {
        "-" => clean,
        _ => guarded(&clean),
    };
    match guarded.contains([',', '"']) {
        true => format!("\"{}\"", guarded.replace('"', "\"\"")),
        false => guarded,
    }
}

/// With a `'` before whatever could begin a formula: at the start, and after a
/// `;`, which some spreadsheets take for the end of a cell.
fn guarded(text: &str) -> String {
    let mut guarded = String::with_capacity(text.len() + 1);
    let mut begins = true;
    for c in text.chars() {
        if begins && ['=', '+', '-', '@'].contains(&c) {
            guarded.push('\'');
        }
        guarded.push(c);
        begins = c == ';';
    }
    guarded
}

#[cfg(test)]
mod tests {
    use super::line;

    #[test]
    fn text_is_kept_in_its_cell() {
        let numbers = ["1".to_string(), "0.5".to_string()];
        let cases = [
            ("plain", "plain"),
            ("-", "-"),
            ("-1+2", "'-1+2"),
            ("=SUM(A1)", "'=SUM(A1)"),
            ("+1", "'+1"),
            ("@now", "'@now"),
            ("a,b", "\"a,b\""),
            ("say \"hi\"", "\"say \"\"hi\"\"\""),
            ("=a,b", "\"'=a,b\""),
            ("two\r\nlines", "two??lines"),
            ("\t=1", "?=1"),
            ("a;=1+1", "a;'=1+1"),
            ("a;b;-c", "a;b;'-c"),
            ("a-b=c", "a-b=c"),
            ("", ""),
        ];

        for (text, cell) in cases {
            assert_eq!(
                line(&[text], &numbers),
                format!("{cell},1,0.5\n"),
                "{text:?}"
            );
        }
        assert_eq!(line(&["a", "b"], &[]), "a,b\n");
    }
}
