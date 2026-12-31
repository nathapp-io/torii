//! `torii requests`.

use clap::Args;

use super::output::{Format, print};
use super::{CliError, older, table};
use crate::admin::RequestInfo;
use crate::admin::client::Client;

/// Said for whatever cannot be read: the parser would quote it, and it may be a
/// key pasted where an id belongs.
pub(super) const USAGE: &str = "\
torii: usage: torii requests [--key ID | --project NAME | --account ID] [--failed]
                             [--since 24h] [--last 50] [--json]
ID is the number that `torii key list` or `torii account list` shows, never a key";

#[derive(Args)]
pub struct RequestsArgs {
    /// Only those of the key with this id
    #[arg(long, value_name = "ID", conflicts_with_all = ["project", "account"])]
    key: Option<i64>,
    /// Only those of the project's keys
    #[arg(long, value_name = "NAME", conflicts_with = "account")]
    project: Option<String>,
    /// Only those that the account with this id answered
    #[arg(long, value_name = "ID")]
    account: Option<i64>,
    /// Only those with a status of 400 or more, or whose reply was cut off
    #[arg(long)]
    failed: bool,
    /// How far back: <n>h or <n>d, at most 90 days
    #[arg(long, default_value = "24h", allow_hyphen_values = true)]
    since: String,
    /// How many to show at most, up to 1000
    #[arg(long, value_name = "N", default_value_t = 50)]
    last: u32,
    #[command(flatten)]
    format: Format,
}

pub(super) async fn run(args: RequestsArgs, client: &Client) -> Result<(), CliError> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let Some(id) = args.key {
        query.append_pair("key", &id.to_string());
    }
    if let Some(name) = &args.project {
        query.append_pair("project", name);
    }
    if let Some(id) = args.account {
        query.append_pair("account", &id.to_string());
    }
    query
        .append_pair("failed", &args.failed.to_string())
        .append_pair("since", &args.since)
        .append_pair("last", &args.last.to_string());
    let target = format!("/requests?{}", query.finish());
    let requests: Vec<RequestInfo> = client.get_report(&target).await.map_err(older)?;
    if args.format.printed(&requests)? {
        return Ok(());
    }
    let rows: Vec<_> = requests.into_iter().map(cells).collect();
    let header = [
        "TIME", "KEY", "PROVIDER", "ACCOUNT", "MODEL", "STATUS", "END", "TOKENS", "COST_USD", "MS",
    ];
    let none = "there is no such request in that time; those that torii refused itself are in \
                `torii refused`";
    print(&table(header, &rows, none))?;
    Ok(())
}

fn cells(request: RequestInfo) -> [String; 10] {
    let dash = |value: Option<String>| value.unwrap_or_else(|| "-".to_string());
    let end = if request.is_cut() { "cut" } else { "-" };
    [
        request.at,
        request.key,
        request.provider,
        dash(request.account),
        dash(request.model),
        request.status.to_string(),
        end.to_string(),
        dash(request.tokens.map(|tokens| tokens.to_string())),
        // One request may cost far less than a cent.
        dash(request.cost_usd.map(|usd| format!("{usd:.6}"))),
        request.latency_ms.to_string(),
    ]
}
