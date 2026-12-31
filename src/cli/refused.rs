//! `torii refused`.

use clap::Args;

use super::output::{Format, print};
use super::{CliError, older, table};
use crate::admin::RefusedRow;
use crate::admin::client::Client;

#[derive(Args)]
pub struct RefusedArgs {
    /// How far back: <n>h or <n>d, at most 90 days are kept
    #[arg(long, default_value = "24h", allow_hyphen_values = true)]
    since: String,
    #[command(flatten)]
    format: Format,
}

pub(super) async fn run(args: RefusedArgs, client: &Client) -> Result<(), CliError> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("since", &args.since)
        .finish();
    let refused: Vec<RefusedRow> = client
        .get(&format!("/refusals?{query}"))
        .await
        .map_err(older)?;
    if args.format.printed(&refused)? {
        return Ok(());
    }
    let rows: Vec<_> = refused
        .into_iter()
        .map(|row| {
            let key = match (row.key, row.key_id) {
                (Some(label), _) => label,
                (None, Some(id)) => format!("#{id}"),
                (None, None) => "-".to_string(),
            };
            [key, row.reason, row.count.to_string(), row.last_hour]
        })
        .collect();
    let header = ["KEY", "REASON", "COUNT", "LAST_HOUR"];
    let none = "no request was refused in that time";
    print(&table(header, &rows, none))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::client::ClientError;

    #[test]
    fn a_gateway_that_does_not_know_the_route_is_said_to_be_older() {
        let refused = |said: &str| older(ClientError::Refused(said.to_string())).to_string();

        assert!(refused("no such route").contains("older version"));
        assert_eq!(refused("another"), "another");
    }
}
