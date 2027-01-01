//! The SQL of sign-ins and refresh claims.

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use super::{Sqlite, check};
use crate::store::accounts::CHATGPT_KIND;
use crate::store::master::Under;
use crate::store::{Account, StoreError};

impl Sqlite {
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
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check::allow(&tx, &under)?;
            // The update applies only to an account of this kind: another
            // kind of that name returns no row.
            let found = tx.query_row(
                "INSERT INTO accounts (provider, name, kind, secret, position)
                 SELECT ?1, ?2, ?3, ?4, COALESCE(MAX(position) + 1, 0)
                 FROM accounts WHERE provider = ?1
                 ON CONFLICT (provider, name) DO UPDATE
                 SET secret = excluded.secret, enabled = 1, disabled_reason = NULL
                 WHERE accounts.kind = excluded.kind
                 RETURNING id, provider, name, kind, position, enabled, disabled_reason",
                params![provider, name, CHATGPT_KIND, secret],
                super::accounts::account,
            );
            let account = match found {
                Ok(account) => account,
                Err(rusqlite::Error::QueryReturnedNoRows) => {
                    return Err(StoreError::DuplicateAccount);
                }
                Err(error) => return Err(error.into()),
            };
            // A new sign-in supersedes a refused or unresolved exchange.
            remove_fence(&tx, account.id)?;
            tx.commit()?;
            Ok(account)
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
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check::allow(&tx, &under)?;
            // A deleted account keeps an empty secret, which is a value a
            // refresh may hold: it must never give the account a secret back.
            let changed = tx.execute(
                "UPDATE accounts SET secret = ?3
                 WHERE id = ?1 AND secret = ?2 AND deleted = 0",
                params![id, old, new],
            )?;
            // With the new tokens the exchange is settled, whoever ends now.
            if changed > 0 {
                remove_fence(&tx, id)?;
            }
            tx.commit()?;
            Ok(changed > 0)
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
            let changed = conn.execute(
                "INSERT INTO refresh_claims (account_id, holder, until) VALUES (?1, ?2, ?4)
                 ON CONFLICT (account_id) DO UPDATE SET holder = ?2, until = ?4
                 WHERE refresh_claims.until <= ?3
                   AND refresh_claims.until < 9223372036854775807",
                params![id, holder, now, until],
            )?;
            Ok(changed > 0)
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
            let changed = conn.execute(
                "UPDATE refresh_claims SET until = ?5
                 WHERE account_id = ?1 AND holder = ?2 AND until > ?4
                 AND EXISTS (SELECT 1 FROM accounts
                   WHERE id = ?1 AND secret = ?3 AND enabled = 1)",
                params![id, holder, sealed, now, i64::MAX],
            )?;
            Ok(changed > 0)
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
            let state = conn
                .query_row(
                    "SELECT enabled, secret, EXISTS (SELECT 1 FROM refresh_claims
                       WHERE account_id = accounts.id AND until = 9223372036854775807)
                     FROM accounts WHERE id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            Ok(state)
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
            conn.execute(
                "INSERT INTO refresh_claims (account_id, holder, until)
                 SELECT ?1, 'ended', ?3 WHERE EXISTS
                   (SELECT 1 FROM accounts WHERE id = ?1 AND secret = ?2)
                 ON CONFLICT (account_id) DO UPDATE SET holder = 'ended', until = ?3",
                params![id, sealed, i64::MAX],
            )?;
            Ok(())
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
            conn.execute(
                "DELETE FROM refresh_claims WHERE account_id = ?1 AND holder = ?2",
                params![id, holder],
            )?;
            Ok(())
        })
        .await
    }
}

/// Removes the account's fence or refusal; an ordinary claim stays.
fn remove_fence(tx: &Transaction<'_>, id: i64) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM refresh_claims WHERE account_id = ?1 AND until = 9223372036854775807",
        [id],
    )?;
    Ok(())
}
