//! What a listing prints for a script.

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
            println!("{text}");
        }
        Ok(self.json)
    }
}
