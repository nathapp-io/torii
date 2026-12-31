//! Printing what a command was asked for.

use std::io::{ErrorKind, Write};

use clap::Args;
use serde::Serialize;

use super::CliError;

#[derive(Args)]
pub struct Format {
    /// Print JSON, for a script; notes still go to stderr
    #[arg(long)]
    pub json: bool,
}

impl Format {
    /// Prints `value` when JSON is asked for, and says whether it was.
    pub fn printed(&self, value: &impl Serialize) -> Result<bool, CliError> {
        if self.json {
            let text = serde_json::to_string_pretty(value).map_err(|_| CliError::Json)?;
            print(&format!("{}\n", escaped(&text)))?;
        }
        Ok(self.json)
    }
}

/// Writes to stdout. A reader that has seen enough, as `head` has, is no
/// failure.
pub(super) fn print(text: &str) -> Result<(), CliError> {
    let mut out = std::io::stdout().lock();
    let written = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    match written {
        Err(error) if error.kind() != ErrorKind::BrokenPipe => Err(CliError::Stdout),
        _ => Ok(()),
    }
}

/// JSON leaves the control characters from U+007F on as they are, and a
/// terminal may act on them. The others are escaped already, but for the line
/// ends that lay it out.
fn escaped(json: &str) -> String {
    let mut text = String::with_capacity(json.len());
    for c in json.chars() {
        match c.is_control() && c != '\n' {
            true => text.push_str(&format!("\\u{:04x}", u32::from(c))),
            false => text.push(c),
        }
    }
    text
}
