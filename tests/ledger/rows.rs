//! Reading the ledger straight from the database.

use std::time::Duration;

use crate::common::{Cell, TestGateway};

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
    /// `None` when the row was stored without the mark.
    pub billable: Option<bool>,
}

/// Waits for the gateway to store the rows it has taken.
async fn stored(gateway: &TestGateway) {
    assert!(gateway.store.flush(Duration::from_secs(10)).await);
}

pub async fn rows(gateway: &TestGateway) -> Vec<Row> {
    stored(gateway).await;
    let sql = "SELECT at, key_id, tag, provider, account_id, wire, model, status, latency_ms,
                      completed, input_tokens, output_tokens, cache_read_tokens,
                      cache_write_tokens, cost_usd, billable
               FROM ledger ORDER BY id";
    let rows = gateway.db.rows(sql).await;
    rows.iter().map(|cells| row(cells)).collect()
}

fn row(cells: &[Cell]) -> Row {
    let number = |index: usize| cells[index].int().unwrap();
    let text = |index: usize| cells[index].text().unwrap();
    Row {
        at: number(0),
        key_id: number(1),
        tag: cells[2].text(),
        provider: text(3),
        account_id: cells[4].int(),
        wire: text(5),
        model: cells[6].text(),
        status: u16::try_from(number(7)).unwrap(),
        latency_ms: number(8),
        completed: number(9) != 0,
        tokens: [10, 11, 12, 13].map(|index: usize| cells[index].int()),
        cost_usd: cells[14].real(),
        billable: cells[15].int().map(|mark| mark != 0),
    }
}

/// The one row there is.
pub async fn only(gateway: &TestGateway) -> Row {
    let mut found = rows(gateway).await;
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

/// Waits up to two seconds for `ready`.
pub async fn within_two_seconds(ready: impl AsyncFn() -> bool) {
    let poll = async {
        while !ready().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(2), poll)
        .await
        .expect("not within two seconds");
}

/// Every text and blob value of every column of every table.
pub async fn dump(gateway: &TestGateway) -> Vec<Vec<u8>> {
    stored(gateway).await;
    gateway.db.every_text_and_blob().await
}
