//! The reset of the master key, and the copy of the database.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::accounts::account;
use super::{Sqlite, check};
use crate::publish;
use crate::store::master::{BEFORE, NAME};
use crate::store::reset::{Cleared, Judged, Reset};
use crate::store::{Account, StoreError};

impl Sqlite {
    pub(in crate::store) async fn reset_master_key(
        &self,
        value: String,
        judged: Judged,
        reason: &str,
        opens: impl Fn(&Account, &[u8]) -> bool + Send + 'static,
    ) -> Result<Reset, StoreError> {
        let reason = reason.to_string();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let stored = tx.query_row(check::SELECT, params![NAME], |row| row.get(0));
            judged.still(stored.optional()?)?;
            let found = {
                let mut statement = tx.prepare(
                    "SELECT id, provider, name, kind, position, enabled, disabled_reason, secret
                     FROM accounts WHERE deleted = 0 ORDER BY provider, position",
                )?;
                let rows = statement
                    .query_map([], |row| Ok((account(row)?, row.get::<_, Vec<u8>>(7)?)))?;
                rows.collect::<Result<Vec<_>, _>>()?
            };
            let (mut cleared, mut kept) = (Vec::new(), 0);
            for (account, sealed) in found {
                let had_secret = !sealed.is_empty();
                if had_secret && opens(&account, &sealed) {
                    kept += 1;
                    continue;
                }
                tx.execute(
                    "UPDATE accounts SET secret = x'', enabled = 0, disabled_reason = ?2
                     WHERE id = ?1",
                    params![account.id, reason],
                )?;
                cleared.push(Cleared {
                    account,
                    had_secret,
                });
            }
            tx.execute(
                "INSERT INTO meta (name, value) VALUES (?1, ?2)
                 ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                params![NAME, value],
            )?;
            tx.execute("DELETE FROM meta WHERE name = ?1", params![BEFORE])?;
            tx.commit()?;
            Ok(Reset { cleared, kept })
        })
        .await
    }

    /// What is in the log beside the database file is copied too.
    pub(in crate::store) async fn copy_to(&self, path: &Path) -> Result<(), StoreError> {
        let path = path.to_path_buf();
        // SQLite fills a file that is empty.
        self.run(move |conn| publish::new_file(&path, |other, _| vacuum_into(conn, other)))
            .await
    }
}

pub(super) fn vacuum_into(conn: &Connection, path: &Path) -> Result<(), StoreError> {
    let text = path.to_str().ok_or_else(|| {
        let message = "the path of the copy is not valid UTF-8";
        std::io::Error::new(std::io::ErrorKind::InvalidInput, message)
    })?;
    conn.execute("VACUUM INTO ?1", [text])?;
    Ok(())
}
