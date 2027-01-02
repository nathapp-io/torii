//! Reading single requests.

use rusqlite::types::Value;

use super::Sqlite;
use crate::store::ledger::Bound;
use crate::store::requests::{sum, time};
use crate::store::{RequestRow, StoreError};

impl Sqlite {
    pub(in crate::store) async fn requests(
        &self,
        (sql, values): (String, Vec<Bound>),
    ) -> Result<Vec<RequestRow>, StoreError> {
        let values: Vec<Value> = values.into_iter().map(Value::from).collect();
        self.run(move |conn| {
            let mut statement = conn.prepare(&sql)?;
            let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
                Ok(RequestRow {
                    at: time(row.get(0)?),
                    key: row.get(1)?,
                    project: row.get(2)?,
                    provider: row.get(3)?,
                    account: row.get(4)?,
                    model: row.get(5)?,
                    tag: row.get(6)?,
                    status: row.get(7)?,
                    latency_ms: row.get::<_, i64>(8)?.unsigned_abs(),
                    completed: row.get(9)?,
                    tokens: sum([row.get(10)?, row.get(11)?, row.get(12)?, row.get(13)?]),
                    cost_usd: row.get(14)?,
                    id: row.get(15)?,
                    provider_request_id: row.get(16)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }
}
