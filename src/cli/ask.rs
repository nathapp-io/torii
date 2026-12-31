//! The question before a command that cannot be taken back.

use std::io::{BufRead, IsTerminal, Write};

use super::CliError;

/// Whether to ask: only a terminal is asked, so that scripts go on working.
pub(super) fn needed(yes: bool) -> bool {
    !yes && std::io::stdin().is_terminal()
}

/// Asks on stderr, as stdout may be on its way to a file.
pub(super) fn confirm(question: &str) -> Result<(), CliError> {
    match agreed(std::io::stdin().lock(), std::io::stderr(), question) {
        Ok(true) => Ok(()),
        // An answer that cannot be read is not a yes.
        Ok(false) | Err(_) => Err(CliError::Declined),
    }
}

fn agreed(mut input: impl BufRead, mut out: impl Write, question: &str) -> std::io::Result<bool> {
    write!(out, "{question} [y/N] ")?;
    out.flush()?;
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        // The end of input leaves the cursor behind the question.
        writeln!(out)?;
    }
    let answer = line.trim();
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

#[cfg(test)]
mod tests;
