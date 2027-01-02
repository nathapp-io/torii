//! `torii status` and `torii usage`.

use std::time::{Duration, SystemTime};

use clap::Args;

use super::output::{Format, print};
use super::{CliError, account, csv, table};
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
    /// A second grouping, for a row of each pair: one of those of --by
    #[arg(long, value_name = "BY")]
    then: Option<String>,
    /// How far back: <n>h or <n>d
    #[arg(long, default_value = "24h", allow_hyphen_values = true)]
    since: String,
    /// Only the usage of the key with this id
    #[arg(long, value_name = "ID")]
    key: Option<i64>,
    /// Only that of the project's keys
    #[arg(long, value_name = "NAME")]
    project: Option<String>,
    /// Only what the account with this id answered
    #[arg(long, value_name = "ID")]
    account: Option<i64>,
    /// Only that of the provider
    #[arg(long, value_name = "NAME")]
    provider: Option<String>,
    /// Only that of the model; `-` for the requests that name none
    #[arg(long, value_name = "NAME", allow_hyphen_values = true)]
    model: Option<String>,
    /// Leave out the usage of deleted keys
    #[arg(long)]
    hide_deleted: bool,
    /// Print comma-separated values, for a spreadsheet
    #[arg(long, conflicts_with = "json")]
    csv: bool,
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
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("by", &args.by)
        .append_pair("since", &args.since);
    // What is not asked for is left out, which an older gateway needs.
    let number = |id: Option<i64>| id.map(|id| id.to_string());
    let asked = [
        ("then", args.then.clone()),
        ("key", number(args.key)),
        ("project", args.project.clone()),
        ("account", number(args.account)),
        ("provider", args.provider.clone()),
        ("model", args.model.clone()),
        ("live_keys", args.hide_deleted.then(|| "true".to_string())),
    ];
    for (name, value) in asked {
        if let Some(value) = value {
            query.append_pair(name, &value);
        }
    }
    let target = format!("/usage?{}", query.finish());
    let usage: Vec<UsageRow> = client.get_report(&target).await?;
    let groupings = [Some(args.by.as_str()), args.then.as_deref()];
    let groupings: Vec<&str> = groupings.into_iter().flatten().collect();
    if args.csv {
        print(&usage_csv(&groupings, &usage))?;
    } else if !args.format.printed(&usage)? {
        print(&usage_table(&groupings, usage))?;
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

/// A header and a line for each row. The cost is the sum of what is known, as
/// in the JSON; `counted` and `unpriced` tell how much of it is missing.
fn usage_csv(groupings: &[&str], usage: &[UsageRow]) -> String {
    let counts = [
        "requests",
        "tokens",
        "cost_usd",
        "unknown_usage",
        "counted",
        "unpriced",
    ];
    let mut text = csv::line(&[groupings, &counts].concat(), &[]);
    for row in usage {
        let names = [Some(row.group.as_str()), row.then.as_deref()];
        let names: Vec<&str> = names.into_iter().flatten().collect();
        let numbers = [
            row.requests.to_string(),
            row.tokens.to_string(),
            row.cost_usd.to_string(),
            row.unknown_usage.to_string(),
            row.counted.to_string(),
            row.unpriced.to_string(),
        ];
        text.push_str(&csv::line(&names, &numbers));
    }
    text
}

const NONE: &str = "there is no usage in that time";

fn usage_table(groupings: &[&str], usage: Vec<UsageRow>) -> String {
    let counts = ["REQUESTS", "TOKENS", "COST_USD", "UNKNOWN_USAGE"];
    let numbers = |row: &UsageRow| {
        let cost = Cost::of(row.cost_usd, row.counted, row.unpriced);
        [
            row.requests.to_string(),
            row.tokens.to_string(),
            cost.to_string(),
            row.unknown_usage.to_string(),
        ]
    };
    let names: Vec<String> = groupings.iter().map(|name| name.to_uppercase()).collect();
    match &names[..] {
        [by, then] => {
            let [requests, tokens, cost, unknown] = counts;
            let header = [by.as_str(), then.as_str(), requests, tokens, cost, unknown];
            let rows: Vec<_> = usage
                .into_iter()
                .map(|row| {
                    let [requests, tokens, cost, unknown] = numbers(&row);
                    let then = row.then.unwrap_or_default();
                    [row.group, then, requests, tokens, cost, unknown]
                })
                .collect();
            table(header, &rows, NONE)
        }
        _ => {
            let [requests, tokens, cost, unknown] = counts;
            let by = names.first().map_or("", String::as_str);
            let header = [by, requests, tokens, cost, unknown];
            let rows: Vec<_> = usage
                .into_iter()
                .map(|row| {
                    let [requests, tokens, cost, unknown] = numbers(&row);
                    [row.group, requests, tokens, cost, unknown]
                })
                .collect();
            table(header, &rows, NONE)
        }
    }
}
