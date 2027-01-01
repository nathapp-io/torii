//! The master key at start: where it is read from, and whether it is the one
//! the database was set up with. Nothing here makes a key that could differ
//! from the one that sealed the stored secrets.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::paths::Home;
use crate::secret::{MasterKey, SHORTEST_SEALED, SecretError};
use crate::store::Store;

/// What is sealed and stored for a later start to open.
const MASTER_CHECK: &[u8] = b"torii master key check";

/// What the gateway runs with from its start on.
pub(crate) struct AtStart {
    pub key: MasterKey,
    /// The stored check value the key opened; `None` when there was none.
    pub check: Option<Vec<u8>>,
}

/// The key `serve` runs with. It comes from `named`, or else from `home`.
/// `shared` is a database that other instances may use: PostgreSQL.
pub(crate) async fn at_start(
    home: &Home,
    named: Option<PathBuf>,
    store: &Store,
    shared: bool,
) -> anyhow::Result<AtStart> {
    let (key, path) = match named {
        Some(path) => (named_key(&path)?, path),
        None => {
            let path = home.master_key();
            (in_home(&path, store, shared).await?, path)
        }
    };
    let check = check(&key, &path, store, shared).await?;
    Ok(AtStart { key, check })
}

/// The key in the file `TORII_MASTER_KEY_FILE` names, which is not made.
fn named_key(path: &Path) -> anyhow::Result<MasterKey> {
    MasterKey::load(path).map_err(|error| match &error {
        SecretError::Io { cause, .. } if cause.kind() == ErrorKind::NotFound => {
            anyhow::anyhow!("{error}; restore it, or see `torii master-key reset` if it is lost")
        }
        _ => error.into(),
    })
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
        return Err(none_for_postgresql(path));
    }
    if !store.list_accounts(None).await?.is_empty() {
        anyhow::bail!(
            "master key is missing but accounts exist; restore {}, or see `torii master-key \
             reset` if it is lost",
            path.display()
        );
    }
    Ok(MasterKey::load_or_create(path)?)
}

fn none_for_postgresql(path: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "there is no master key at {}, and torii makes none for PostgreSQL: restore the key \
         this database was set up with, or see `torii master-key reset` if it is lost; for a \
         new database run `torii master-key new` and keep its output there or in a file named \
         by TORII_MASTER_KEY_FILE",
        path.display()
    )
}

/// The key a reset is to give the database, read from where a start reads it,
/// and where that is. `None` when there is no key in the home on SQLite, where
/// the reset makes one.
pub(crate) fn for_reset(
    home: &Home,
    named: Option<PathBuf>,
    shared: bool,
) -> anyhow::Result<(PathBuf, Option<MasterKey>)> {
    if let Some(path) = named {
        let key = MasterKey::load(&path)?;
        return Ok((path, Some(key)));
    }
    let path = home.master_key();
    let present = path
        .try_exists()
        .with_context(|| format!("cannot look for {}", path.display()))?;
    if !present && path.symlink_metadata().is_ok() {
        anyhow::bail!(
            "{} is a symbolic link to a file that is not there; restore that file, or remove \
             the link",
            path.display()
        );
    }
    let key = match present {
        true => Some(MasterKey::load(&path)?),
        false if shared => anyhow::bail!(
            "there is no master key at {}, and the reset makes none for PostgreSQL: make one \
             with `torii master-key new`, keep its output there, or in a file that \
             TORII_MASTER_KEY_FILE names for the service too, and run this again",
            path.display()
        ),
        false => None,
    };
    Ok((path, key))
}

/// A check value for `key`, to be stored.
pub(crate) fn check_value(key: &MasterKey) -> Vec<u8> {
    key.seal(MASTER_CHECK)
}

/// Refuses a key that is not the database's, and stores the check value where
/// there is none. Says how many accounts the key does not open, and returns the
/// check value it does open.
async fn check(
    key: &MasterKey,
    path: &Path,
    store: &Store,
    shared: bool,
) -> anyhow::Result<Option<Vec<u8>>> {
    // Read before the check value: an instance stores that before it adds an
    // account, so one that is seen here has its check value seen below.
    let accounts = store.list_accounts(None).await?;
    // An account may have no secret, which says nothing about the key.
    let (mut secrets, mut unreadable) = (0, 0);
    for account in &accounts {
        let sealed = store.account_secret(account.id).await?;
        if !sealed.is_empty() {
            secrets += 1;
            unreadable += usize::from(key.open(&sealed).is_err());
        }
    }
    let opens = |sealed: &[u8]| key.open(sealed).is_ok_and(|plain| *plain == MASTER_CHECK);
    let stored = match store.master_check().await? {
        Some(other) if !opens(&other) && !shared && accounts.is_empty() => {
            store.replace_master_check(&key.seal(MASTER_CHECK)).await?;
            store.master_check().await?
        }
        None if secrets == 0 || unreadable < secrets => {
            Some(store.keep_master_check(&key.seal(MASTER_CHECK)).await?)
        }
        found => found,
    };
    // What is stored decides: another instance may have stored it just now.
    if let Some(stored) = stored.as_deref().filter(|stored| !opens(stored)) {
        if stored.len() < SHORTEST_SEALED {
            anyhow::bail!(
                "the master key check value stored in this database is damaged; restore the \
                 database from a copy"
            );
        }
        anyhow::bail!(
            "the master key is not the one this database was set up with (read from {}); if that \
             key is lost, see torii master-key reset",
            path.display()
        );
    }
    if unreadable > 0 {
        tracing::warn!(
            count = unreadable,
            "some stored secrets could not be opened"
        );
    }
    Ok(stored)
}
