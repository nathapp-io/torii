//! Reading the ledger straight from the database file.

use std::time::Duration;

use rusqlite::Connection;
use rusqlite::types::Value;

use crate::common::TestGateway;

#[derive(Debug)]
pub struct Row {
    pub at: i64,
    pub key_id: i64,
    pub tag: Option<String>,
    pub provider: String,
    pub account_id: Option<i64>,
    pub wire: String,
    pub model: Option<String>,
    pub status: u16,
    pub latency_ms: i64,
    pub completed: bool,
    pub tokens: [Option<i64>; 4],
    pub cost_usd: Option<f64>,
}

fn open(gateway: &TestGateway) -> Connection {
    Connection::open(gateway.home.path().join("gateway.db")).unwrap()
}

pub fn rows(gateway: &TestGateway) -> Vec<Row> {
    let conn = open(gateway);
    let mut statement = conn
        .prepare(
            "SELECT at, key_id, tag, provider, account_id, wire, model, status, latency_ms,
                    completed, input_tokens, output_tokens, cache_read_tokens,
                    cache_write_tokens, cost_usd
             FROM ledger ORDER BY id",
        )
        .unwrap();
    let rows = statement.query_map([], |row| {
        Ok(Row {
            at: row.get(0)?,
            key_id: row.get(1)?,
            tag: row.get(2)?,
            provider: row.get(3)?,
            account_id: row.get(4)?,
            wire: row.get(5)?,
            model: row.get(6)?,
            status: row.get(7)?,
            latency_ms: row.get(8)?,
            completed: row.get(9)?,
            tokens: [row.get(10)?, row.get(11)?, row.get(12)?, row.get(13)?],
            cost_usd: row.get(14)?,
        })
    });
    rows.unwrap().map(Result::unwrap).collect()
}

/// The one row there is.
pub fn only(gateway: &TestGateway) -> Row {
    let mut found = rows(gateway);
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

/// Waits up to two seconds for `ready`.
pub async fn within_two_seconds(ready: impl Fn() -> bool) {
    let poll = async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(2), poll)
        .await
        .expect("not within two seconds");
}

/// Every text and blob value of every column of every table.
pub fn dump(gateway: &TestGateway) -> Vec<Vec<u8>> {
    let conn = open(gateway);
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut values = Vec::new();
    for table in tables {
        let mut statement = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let columns = statement.column_count();
        let mut found = statement.query([]).unwrap();
        while let Some(row) = found.next().unwrap() {
            for column in 0..columns {
                match row.get(column).unwrap() {
                    Value::Text(text) => values.push(text.into_bytes()),
                    Value::Blob(blob) => values.push(blob),
                    _ => {}
                }
            }
        }
    }
    values
}
