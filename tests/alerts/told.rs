//! A gateway, the alerts it told, and how a test brings trouble about.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use torii::alerts::Alerting;
use torii::clock::Clock;
use torii::limits::parse_rule;
use torii::pool::Outcome;
use torii::store::LedgerRow;
use torii::usage::Usage;
use torii::wire::Wire;

use super::MINUTE;
use super::common::TestGateway;

/// A gateway whose alerts go to a file, a line each.
pub struct Told {
    pub gateway: TestGateway,
    pub alerting: Alerting,
    pub file: PathBuf,
    read: usize,
    _dir: tempfile::TempDir,
}

impl Told {
    pub async fn new() -> Told {
        Told::by("cat >> \"$0\"; echo >> \"$0\"", "").await
    }

    /// `line` is run by a shell, with the file as `$0`.
    pub async fn by(line: &str, more: &str) -> Told {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("told");
        let command = serde_json::to_string(&["/bin/sh", "-c", line, file.to_str().unwrap()]);
        let toml = format!(
            "[alerts]\ncommand = {}\n{more}\n[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n\
             [providers.spare]\nbase_url = \"http://127.0.0.1:1\"\n",
            command.unwrap()
        );
        Told {
            gateway: TestGateway::start(&toml).await,
            alerting: Alerting::default(),
            file,
            read: 0,
            _dir: dir,
        }
    }

    /// What is told now that was not before.
    pub async fn now(&mut self) -> Vec<Value> {
        self.alerting.look(&self.gateway.state).await;
        let text = std::fs::read_to_string(&self.file).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let new = lines[self.read..].iter();
        let new = new
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        self.read = lines.len();
        new
    }

    pub async fn texts(&mut self) -> Vec<String> {
        let told = self.now().await;
        told.iter()
            .map(|alert| alert["text"].as_str().unwrap().to_string())
            .collect()
    }

    /// `texts` of each of the next minutes, together.
    pub async fn over(&mut self, minutes: u32) -> Vec<String> {
        let mut all = Vec::new();
        for _ in 0..minutes {
            self.gateway.clock.advance(MINUTE);
            all.extend(self.texts().await);
        }
        all
    }

    /// Has the account rest for `rest`.
    pub fn rest(&self, id: i64, rest: Duration) {
        let quota = Outcome::Quota {
            retry_after: Some(rest),
        };
        let pool = &self.gateway.pool;
        pool.report(pool.taken(id), &quota).unwrap();
    }

    pub fn serve(&self, id: i64) {
        let pool = &self.gateway.pool;
        pool.report(pool.taken(id), &Outcome::Ok).unwrap();
    }

    pub async fn key(&self, project: &str, label: &str, limits: &[&str]) -> i64 {
        let rules: Vec<_> = limits
            .iter()
            .map(|rule| parse_rule(rule).unwrap())
            .collect();
        let store = &self.gateway.store;
        let made = store.create_key_in(project, label, None, &rules).await;
        made.unwrap().0.id
    }

    pub async fn use_key(&self, key_id: i64, times: u32) {
        for _ in 0..times {
            self.gateway.store.record(self.row(key_id));
        }
        assert!(self.gateway.store.flush(MINUTE).await);
    }

    pub fn row(&self, key_id: i64) -> LedgerRow {
        LedgerRow {
            at: self.gateway.clock.now(),
            key_id,
            project_id: 1,
            tag: None,
            provider: "prov".to_string(),
            account_id: None,
            wire: Wire::AnthropicMessages,
            model: None,
            status: 200,
            latency_ms: 5,
            completed: true,
            usage: Usage::default(),
            cost_usd: None,
            billable: false,
            provider_request_id: None,
        }
    }
}
