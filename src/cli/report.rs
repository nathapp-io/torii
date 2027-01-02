//! `torii status` and `torii usage`.

use std::time::{Duration, SystemTime};

use clap::Args;

use super::output::{Format, print};
use super::{CliError, account, table};
use crate::admin::client::Client;
use crate::admin::report::{DAY_SECS, Kept, span};
use crate::admin::{StatusRow, UsageRow};
use crate::calendar::rfc3339;
use crate::cost::Cost;
use crate::quota::words;

#[derive(Args)]
pub struct UsageArgs {
    /// key, project, provider, account, model or tag
    #[arg(long, default_value = "key")]
    by: String,
    /// How far back: <n>h or <n>d
    #[arg(long, default_value = "24h", allow_hyphen_values = true)]
    since: String,
    #[command(flatten)]
    format: Format,
}

pub(super) async fn status(format: &Format, client: &Client) -> Result<(), CliError> {
    let status: Vec<StatusRow> = client.get_report("/status").await?;
    if format.printed(&status)? {
        return Ok(());
    }
    let now = rfc3339(SystemTime::now());
    let rows: Vec<_> = status
        .into_iter()
        .map(|row| {
            let quota = words(&row.account.quota, &now);
            let [id, provider, name, state, until, reason] = account::cells(row.account);
            let (requests, tokens) = (row.requests.to_string(), row.tokens.to_string());
            let sessions = row.sessions.to_string();
            [
                id, provider, name, state, until, reason, requests, tokens, sessions, quota,
            ]
        })
        .collect();
    let header = [
        "ID", "PROVIDER", "NAME", "STATE", "UNTIL", "REASON", "REQUESTS", "TOKENS", "SESSIONS",
        "QUOTA",
    ];
    print(&table(header, &rows, "there are no accounts"))?;
    Ok(())
}

pub(super) async fn usage(args: UsageArgs, client: &Client) -> Result<(), CliError> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("by", &args.by)
        .append_pair("since", &args.since)
        .finish();
    let usage: Vec<UsageRow> = client.get_report(&format!("/usage?{query}")).await?;
    if !args.format.printed(&usage)? {
        print(&usage_table(&args.by, usage))?;
    }
    // An older gateway does not know the route, and keeps all.
    if let Ok(Kept { days: Some(days) }) = client.get("/usage/kept").await
        && span(&args.since).is_ok_and(|span| span > Duration::from_secs(days * DAY_SECS))
    {
        eprintln!(
            "usage is kept for {days} days: of what is older, only the last request of a key is in it"
        );
    }
    Ok(())
}

fn usage_table(by: &str, usage: Vec<UsageRow>) -> String {
    let rows: Vec<_> = usage
        .into_iter()
        .map(|row| {
            let cost = Cost::of(row.cost_usd, row.counted, row.unpriced);
            [
                row.group,
                row.requests.to_string(),
                row.tokens.to_string(),
                cost.to_string(),
                row.unknown_usage.to_string(),
            ]
        })
        .collect();
    let group = by.to_uppercase();
    let header = [
        group.as_str(),
        "REQUESTS",
        "TOKENS",
        "COST_USD",
        "UNKNOWN_USAGE",
    ];
    table(header, &rows, "there is no usage in that time")
}
