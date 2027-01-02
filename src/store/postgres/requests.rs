//! Reading single requests.

use sqlx::Row;

use super::Postgres;
use crate::store::ledger::Bound;
use crate::store::requests::{sum, time};
use crate::store::{RequestFilter, RequestRow, StoreError};

impl Postgres {
    pub(in crate::store) async fn requests(
        &self,
        filter: RequestFilter,
    ) -> Result<Vec<RequestRow>, StoreError> {
        let (sql, values) = filter.sql('$');
        let values = values.into_iter().map(Bound::from).collect();
        self.read_report(sql, values, |row| {
            let counts = [
                row.try_get(10)?,
                row.try_get(11)?,
                row.try_get(12)?,
                row.try_get(13)?,
            ];
            Ok(RequestRow {
                at: time(row.try_get(0)?),
                key: row.try_get(1)?,
                project: row.try_get(2)?,
                provider: row.try_get(3)?,
                account: row.try_get(4)?,
                model: row.try_get(5)?,
                tag: row.try_get(6)?,
                // Written from a `u16`.
                status: u16::try_from(row.try_get::<i32, _>(7)?).unwrap_or(0),
                latency_ms: row.try_get::<i64, _>(8)?.unsigned_abs(),
                completed: row.try_get(9)?,
                tokens: sum(counts),
                cost_usd: row.try_get(14)?,
            })
        })
        .await
    }
}
