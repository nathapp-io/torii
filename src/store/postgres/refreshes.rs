//! The SQL of sign-ins and refresh claims.

use sqlx::PgConnection;

use super::accounts::{account, lock_accounts};
use super::{Postgres, begin, check};
use crate::store::accounts::CHATGPT_KIND;
use crate::store::master::Under;
use crate::store::{Account, StoreError};

impl Postgres {
    pub(in crate::store) async fn sign_in_account(
        &self,
        provider: &str,
        name: &str,
        sealed_secret: &[u8],
        under: Under,
    ) -> Result<Account, StoreError> {
        let (provider, name) = (provider.to_string(), name.to_string());
        let secret = sealed_secret.to_vec();
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = lock_accounts(conn, &provider).await?;
                check::allow(&mut tx, &under).await?;
                // The update applies only to an account of this kind: another
                // kind of that name returns no row.
                let found = sqlx::query(
                    "INSERT INTO accounts (provider, name, kind, secret, position)
                     SELECT $1, $2, $3, $4, COALESCE(MAX(position) + 1, 0)
                     FROM accounts WHERE provider = $1
                     ON CONFLICT (provider, name) DO UPDATE
                     SET secret = excluded.secret, enabled = TRUE, disabled_reason = NULL
                     WHERE accounts.kind = excluded.kind
                     RETURNING id, provider, name, kind, position, enabled, disabled_reason",
                )
                .bind(provider)
                .bind(name)
                .bind(CHATGPT_KIND)
                .bind(secret)
                .fetch_optional(&mut *tx)
                .await?;
                let added = account(&found.ok_or(StoreError::DuplicateAccount)?)?;
                // A new sign-in supersedes a refused or unresolved exchange.
                remove_fence(&mut tx, added.id).await?;
                tx.commit().await?;
                Ok(added)
            })
        })
        .await
    }

    pub(in crate::store) async fn refreshed(
        &self,
        id: i64,
        old: &[u8],
        new: &[u8],
        under: Under,
    ) -> Result<bool, StoreError> {
        let (old, new) = (old.to_vec(), new.to_vec());
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                check::allow(&mut tx, &under).await?;
                // A deleted account keeps an empty secret, which is a value
                // a refresh may hold: it must never give the account a
                // secret back.
                let done = sqlx::query(
                    "UPDATE accounts SET secret = $3
                     WHERE id = $1 AND secret = $2 AND NOT deleted",
                )
                .bind(id)
                .bind(old)
                .bind(new)
                .execute(&mut *tx)
                .await?;
                let changed = done.rows_affected() > 0;
                // With the new tokens the exchange is settled, whoever ends now.
                if changed {
                    remove_fence(&mut tx, id).await?;
                }
                tx.commit().await?;
                Ok(changed)
            })
        })
        .await
    }

    pub(in crate::store) async fn claim_refresh(
        &self,
        id: i64,
        holder: &str,
        now: i64,
        until: i64,
    ) -> Result<bool, StoreError> {
        let holder = holder.to_string();
        self.run(move |conn| {
            Box::pin(async move {
                let done = sqlx::query(
                    "INSERT INTO refresh_claims (account_id, holder, until) VALUES ($1, $2, $4)
                     ON CONFLICT (account_id) DO UPDATE SET holder = $2, until = $4
                     WHERE refresh_claims.until <= $3
                   AND refresh_claims.until < 9223372036854775807",
                )
                .bind(id)
                .bind(holder)
                .bind(now)
                .bind(until)
                .execute(conn)
                .await?;
                Ok(done.rows_affected() > 0)
            })
        })
        .await
    }

    pub(in crate::store) async fn fence_refresh(
        &self,
        id: i64,
        holder: &str,
        sealed: &[u8],
        now: i64,
    ) -> Result<bool, StoreError> {
        let (holder, sealed) = (holder.to_string(), sealed.to_vec());
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                // Same lock order as sign-in and refusal: account, then claim.
                let found = sqlx::query(
                    "SELECT 1 FROM accounts WHERE id = $1 AND secret = $2 AND enabled FOR UPDATE",
                )
                .bind(id)
                .bind(sealed)
                .fetch_optional(&mut *tx)
                .await?;
                let mut fenced = false;
                if found.is_some() {
                    fenced = sqlx::query(
                        "UPDATE refresh_claims SET until = $4
                         WHERE account_id = $1 AND holder = $2 AND until > $3",
                    )
                    .bind(id)
                    .bind(holder)
                    .bind(now)
                    .bind(i64::MAX)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected()
                        > 0;
                }
                tx.commit().await?;
                Ok(fenced)
            })
        })
        .await
    }

    /// Enabled, the sealed secret and whether an issuer exchange is fenced,
    /// in one read.
    pub(in crate::store) async fn account_state(
        &self,
        id: i64,
    ) -> Result<Option<(bool, Vec<u8>, bool)>, StoreError> {
        self.run(move |conn| {
            Box::pin(async move {
                let state = sqlx::query_as::<_, (bool, Vec<u8>, bool)>(
                    "SELECT enabled, secret, EXISTS (SELECT 1 FROM refresh_claims
                       WHERE account_id = accounts.id AND until = 9223372036854775807)
                     FROM accounts WHERE id = $1",
                )
                .bind(id)
                .fetch_optional(conn)
                .await?;
                Ok(state)
            })
        })
        .await
    }

    /// Records that the issuer refused `sealed` for good, if it is still the
    /// account's secret. The mark never expires; a new sign-in removes it.
    pub(in crate::store) async fn mark_refresh_ended(
        &self,
        id: i64,
        sealed: &[u8],
    ) -> Result<(), StoreError> {
        let sealed = sealed.to_vec();
        self.run(move |conn| {
            Box::pin(async move {
                let mut tx = begin(conn).await?;
                // The row lock serialises with a sign-in: either it replaced
                // the secret first and nothing matches, or it waits and then
                // removes the marker.
                let locked =
                    sqlx::query("SELECT 1 FROM accounts WHERE id = $1 AND secret = $2 FOR UPDATE")
                        .bind(id)
                        .bind(&sealed)
                        .fetch_optional(&mut *tx)
                        .await?;
                if locked.is_some() {
                    sqlx::query(
                        "INSERT INTO refresh_claims (account_id, holder, until)
                         VALUES ($1, 'ended', $2)
                         ON CONFLICT (account_id) DO UPDATE SET holder = 'ended', until = $2",
                    )
                    .bind(id)
                    .bind(i64::MAX)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                Ok(())
            })
        })
        .await
    }

    pub(in crate::store) async fn release_refresh(
        &self,
        id: i64,
        holder: &str,
    ) -> Result<(), StoreError> {
        let holder = holder.to_string();
        self.run(move |conn| {
            Box::pin(async move {
                sqlx::query("DELETE FROM refresh_claims WHERE account_id = $1 AND holder = $2")
                    .bind(id)
                    .bind(holder)
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .await
    }
}

/// Removes the account's fence or refusal; an ordinary claim stays.
async fn remove_fence(tx: &mut PgConnection, id: i64) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM refresh_claims WHERE account_id = $1 AND until = 9223372036854775807")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}
