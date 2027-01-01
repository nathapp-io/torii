//! `torii health`.

use clap::Args;

use super::output::{Format, print};
use super::{CliError, older, table};
use crate::admin::client::Client;
use crate::admin::{Health, ProviderHealth};

#[derive(Args)]
pub struct HealthArgs {
    /// How far back: <n>h or <n>d, at most 90 days
    #[arg(long, default_value = "24h", allow_hyphen_values = true)]
    since: String,
    #[command(flatten)]
    format: Format,
}

pub(super) async fn run(args: HealthArgs, client: &Client) -> Result<(), CliError> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("since", &args.since)
        .finish();
    let target = format!("/health?{query}");
    let providers: Vec<ProviderHealth> = client.get(&target).await.map_err(older)?;
    if args.format.printed(&providers)? {
        return Ok(());
    }
    let mut rows = Vec::new();
    for provider in providers {
        let all =
            (provider.accounts.len() > 1).then(|| row(&provider.provider, "(all)", &provider.all));
        let accounts = provider.accounts.iter();
        rows.extend(accounts.map(|one| row(&provider.provider, &one.name, &one.health)));
        rows.extend(all);
    }
    let header = [
        "PROVIDER",
        "ACCOUNT",
        "ATTEMPTS",
        "FAILED",
        "QUOTA",
        "REFUSED",
        "ERRORS",
        "NO_REPLY",
        "REJECTED",
        "UNANSWERED",
        "USUAL_MS",
        "SLOW_MS",
    ];
    print(&table(header, &rows, "there are no accounts"))?;
    Ok(())
}

fn row(provider: &str, account: &str, health: &Health) -> [String; 12] {
    let dash = |value: Option<String>| value.unwrap_or_else(|| "-".to_string());
    [
        provider.to_string(),
        account.to_string(),
        health.attempts.to_string(),
        dash(
            health
                .failed_percent
                .map(|percent| format!("{percent:.1}%")),
        ),
        health.quota.to_string(),
        health.refused.to_string(),
        health.errors.to_string(),
        health.no_reply.to_string(),
        health.rejected.to_string(),
        health.unanswered.to_string(),
        dash(health.usual_ms.map(|ms| ms.to_string())),
        dash(health.slow_ms.map(|ms| ms.to_string())),
    ]
}
