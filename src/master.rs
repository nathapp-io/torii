//! The master key at start: where it is read from, and whether it is the one
//! the database was set up with. Nothing here makes a key that could differ
//! from the one that sealed the stored secrets.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::paths::Home;
use crate::secret::{MasterKey, SHORTEST_SEALED};
use crate::store::Store;

/// What is sealed and stored for a later start to open.
const MASTER_CHECK: &[u8] = b"torii master key check";

/// The key `serve` runs with. It comes from `named`, or else from `home`.
/// `shared` is a database that other instances may use: PostgreSQL.
pub(crate) async fn at_start(
    home: &Home,
    named: Option<PathBuf>,
    store: &Store,
    shared: bool,
) -> anyhow::Result<MasterKey> {
    let (key, path) = match named {
        Some(path) => (MasterKey::load(&path)?, path),
        None => {
            let path = home.master_key();
            (in_home(&path, store, shared).await?, path)
        }
    };
    check(&key, &path, store, shared).await?;
    Ok(key)
}

/// The key in the home. A new one is made only on SQLite and only while there
/// are no accounts: it could not open the secrets of those there are.
async fn in_home(path: &Path, store: &Store, shared: bool) -> anyhow::Result<MasterKey> {
    let present = path
        .try_exists()
        .with_context(|| format!("cannot look for {}", path.display()))?;
    if present {
        return Ok(MasterKey::load(path)?);
    }
    if shared {
        anyhow::bail!(
            "there is no master key at {}, and torii makes none for PostgreSQL: restore the key \
             this database was set up with, or for a new database run `torii master-key new` and \
             keep its output there or in a file named by TORII_MASTER_KEY_FILE",
            path.display()
        );
    }
    if !store.list_accounts(None).await?.is_empty() {
        anyhow::bail!(
            "master key is missing but accounts exist; restore {} or remove the accounts",
            path.display()
        );
    }
    Ok(MasterKey::load_or_create(path)?)
}

/// Refuses a key that is not the database's, and stores the check value where
/// there is none. Says how many accounts the key does not open.
async fn check(key: &MasterKey, path: &Path, store: &Store, shared: bool) -> anyhow::Result<()> {
    // Read before the check value: an instance stores that before it adds an
    // account, so one that is seen here has its check value seen below.
    let accounts = store.list_accounts(None).await?;
    let mut unreadable = 0;
    for account in &accounts {
        let sealed = store.account_secret(account.id).await?;
        unreadable += usize::from(key.open(&sealed).is_err());
    }
    let opens = |sealed: &[u8]| key.open(sealed).is_ok_and(|plain| plain == MASTER_CHECK);
    let stored = match store.master_check().await? {
        Some(other) if !opens(&other) && !shared && accounts.is_empty() => {
            store.replace_master_check(&key.seal(MASTER_CHECK)).await?;
            store.master_check().await?
        }
        None if accounts.is_empty() || unreadable < accounts.len() => {
            Some(store.keep_master_check(&key.seal(MASTER_CHECK)).await?)
        }
        found => found,
    };
    // What is stored decides: another instance may have stored it just now.
    if let Some(stored) = stored.filter(|stored| !opens(stored)) {
        if stored.len() < SHORTEST_SEALED {
            anyhow::bail!(
                "the master key check value stored in this database is damaged; restore the \
                 database from a copy"
            );
        }
        anyhow::bail!(
            "the master key is not the one this database was set up with (read from {})",
            path.display()
        );
    }
    if unreadable > 0 {
        tracing::warn!(
            count = unreadable,
            "some stored secrets could not be opened"
        );
    }
    Ok(())
}
