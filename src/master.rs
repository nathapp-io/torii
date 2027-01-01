//! The master key at start: where it is read from, and whether it is the one
//! the database was set up with. Nothing here makes a key that could differ
//! from the one that sealed the stored secrets.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::paths::Home;
use crate::sealer::Sealer;
use crate::secret::{MasterKey, SHORTEST_SEALED, SecretError};
use crate::store::Store;

pub(crate) mod handover;

/// What the gateway runs with from its start on.
pub(crate) struct AtStart {
    pub key: Sealer,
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
            (in_home(home, &path, store, shared).await?, path)
        }
    };
    check(key, &path, home, store, shared).await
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
async fn in_home(
    home: &Home,
    path: &Path,
    store: &Store,
    shared: bool,
) -> anyhow::Result<MasterKey> {
    let present = path
        .try_exists()
        .with_context(|| format!("cannot look for {}", path.display()))?;
    if present {
        return settled(home, MasterKey::load(path)?, store).await;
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

/// `key`, or the one that a rotation which was cut off has given the database
/// and not put in its place yet; then this does so.
async fn settled(home: &Home, key: MasterKey, store: &Store) -> anyhow::Result<MasterKey> {
    if !handover::is_waiting(home)? {
        return Ok(key);
    }
    let Some(check) = store.master_check().await? else {
        return Ok(key);
    };
    let key = match Sealer::of_database(key, &check) {
        Ok(right) => {
            tracing::warn!(
                file = handover::NEXT,
                "a master key waits in the home that this database does not have: `torii \
                 master-key rotate` was cut off before it changed the database, or the file is \
                 from another one; that command, run again, gives the database this key"
            );
            return Ok(right.into_key());
        }
        Err(key) => key,
    };
    let Ok(new) = Sealer::of_database(MasterKey::load(&handover::next(home))?, &check) else {
        // Which is refused with what is known about it.
        return Ok(key);
    };
    handover::keep(home, &key)?;
    handover::take_over(home)?;
    tracing::info!("finished a rotation of the master key that was cut off");
    Ok(new.into_key())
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

/// Refuses a key that is not the database's, and stores the check value where
/// there is none. Says how many accounts the key does not open.
async fn check(
    key: MasterKey,
    path: &Path,
    home: &Home,
    store: &Store,
    shared: bool,
) -> anyhow::Result<AtStart> {
    // Read before the check value: an instance stores that before it adds an
    // account, so one that is seen here has its check value seen below.
    let accounts = store.list_accounts(None).await?;
    let found = store.master_check().await?;
    let key = match &found {
        Some(check) => Sealer::of_database(key, check),
        None => Err(key),
    };
    // Where no check value says how the secrets are sealed, the schema does.
    let (key, right) = match key {
        Ok(key) => (key, true),
        Err(key) => (Sealer::new(key, store.secrets_tied().await?), false),
    };
    // An account may have no secret, which says nothing about the key.
    let (mut secrets, mut unreadable) = (0, 0);
    for account in &accounts {
        let sealed = store.account_secret(account.id).await?;
        if !sealed.is_empty() {
            secrets += 1;
            unreadable += usize::from(key.open(account, &sealed).is_err());
        }
    }
    let stored = match found {
        Some(_) if !right && !shared && accounts.is_empty() => {
            store.replace_master_check(&key.check_value()).await?;
            store.master_check().await?
        }
        None if secrets == 0 || unreadable < secrets => {
            Some(store.keep_master_check(&key.check_value()).await?)
        }
        found => found,
    };
    // What is stored decides: another instance may have stored it just now.
    if let Some(stored) = stored.as_deref().filter(|stored| !key.opens(stored)) {
        if stored.len() < SHORTEST_SEALED {
            anyhow::bail!(
                "the master key check value stored in this database is damaged; restore the \
                 database from a copy"
            );
        }
        let more = match handover::right_key(home, store, Some(key.key()), stored).await? {
            Some(known) => known,
            None if key.is_tied() => "it has been changed with `torii master-key rotate` since; \
                 use the newest key, and only if that is lost, see torii master-key reset"
                .to_string(),
            None => "if that key is lost, see torii master-key reset".to_string(),
        };
        anyhow::bail!(
            "the master key is not the one this database was set up with (read from {}); {more}",
            path.display()
        );
    }
    if unreadable > 0 {
        tracing::warn!(
            count = unreadable,
            "some stored secrets could not be opened"
        );
    }
    Ok(AtStart { key, check: stored })
}
