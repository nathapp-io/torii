//! The SQL of the conversations bound to an account, which every instance of
//! the gateway reads and writes.

use std::collections::HashMap;
use std::time::Duration;

use sqlx::Row;

use super::Postgres;
use crate::store::{LIFETIME, REFRESH, StoreError};

impl Postgres {
    /// The account the conversation is bound to, if a live row names one.
    pub(in crate::store) async fn session_bound(
        &self,
        provider: &str,
        session: &[u8],
        now: i64,
    ) -> Result<Option<i64>, StoreError> {
        let (provider, session) = (provider.to_string(), session.to_vec());
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "SELECT account_id FROM sessions
                           WHERE provider = $1 AND session = $2 AND used_at > $3 - $4";
                let found = sqlx::query_scalar(sql)
                    .bind(provider)
                    .bind(session)
                    .bind(now)
                    .bind(span(LIFETIME))
                    .fetch_optional(conn)
                    .await?;
                Ok(found)
            })
        })
        .await
    }

    /// Writes the account that answered, as the row allows: the check and the
    /// write are one statement, so that two instances cannot both win.
    pub(in crate::store) async fn session_bind(
        &self,
        provider: &str,
        session: &[u8],
        read: Option<i64>,
        account_id: i64,
        now: i64,
    ) -> Result<(), StoreError> {
        let (provider, session) = (provider.to_string(), session.to_vec());
        self.run(move |conn| {
            Box::pin(async move {
                // An expired row, or one that still names the account the
                // request read, is the one this write is for. A row that names
                // another account has been moved since, and that move stands.
                // A binding that has not changed is written again only once it
                // is five minutes old, so that every request does not write.
                let sql = "INSERT INTO sessions (provider, session, account_id, used_at)
                           VALUES ($1, $2, $3, $4)
                           ON CONFLICT (provider, session) DO UPDATE
                           SET account_id = EXCLUDED.account_id, used_at = EXCLUDED.used_at
                           WHERE sessions.used_at <= $4 - $5
                              OR (sessions.account_id IS NOT DISTINCT FROM $6
                                  AND (sessions.account_id <> $3
                                       OR sessions.used_at <= $4 - $7))";
                sqlx::query(sql)
                    .bind(provider)
                    .bind(session)
                    .bind(account_id)
                    .bind(now)
                    .bind(span(LIFETIME))
                    .bind(read)
                    .bind(span(REFRESH))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .await
    }

    /// Deletes the rows whose `used_at` is an hour old or more.
    pub(in crate::store) async fn sessions_expired(&self, now: i64) -> Result<(), StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "DELETE FROM sessions WHERE used_at <= $1 - $2";
                sqlx::query(sql)
                    .bind(now)
                    .bind(span(LIFETIME))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .await
    }

    /// The number of live sessions bound to each account that has any.
    pub(in crate::store) async fn session_counts(
        &self,
        now: i64,
    ) -> Result<HashMap<i64, u64>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let sql = "SELECT account_id, COUNT(*) FROM sessions
                           WHERE used_at > $1 - $2 GROUP BY account_id";
                let rows = sqlx::query(sql)
                    .bind(now)
                    .bind(span(LIFETIME))
                    .fetch_all(conn)
                    .await?;
                let mut counts = HashMap::new();
                for row in rows {
                    let account_id: i64 = row.try_get(0)?;
                    let count: i64 = row.try_get(1)?;
                    counts.insert(account_id, u64::try_from(count).unwrap_or_default());
                }
                Ok(counts)
            })
        })
        .await
    }
}

/// `span` as the number of milliseconds `used_at` is in.
fn span(span: Duration) -> i64 {
    i64::try_from(span.as_millis()).unwrap_or(i64::MAX)
}
