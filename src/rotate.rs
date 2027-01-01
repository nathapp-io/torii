//! Gives the database a new master key and keeps every secret. Each is tied to
//! its account from then on. A run that is cut off at any point leaves a
//! database that the next start, or the next run, finds the key for.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::Setup;
use crate::admin::socket::{self, SocketError};
use crate::master::handover;
use crate::paths::Home;
use crate::publish;
use crate::reset::{check_there, open};
use crate::sealer::{Sealer, opens};
use crate::secret::MasterKey;
use crate::store::{Store, StoreError};

pub(crate) const COPY_NAME: &str = "gateway.db.before-rotate-";

/// What a rotation did. It holds no key and no secret.
pub struct Rotated {
    /// How many secrets were sealed anew; `None` when the database had its new
    /// key already, from a run that was cut off, and only the files were left.
    pub sealed: Option<usize>,
    /// The copy of a SQLite database made before.
    pub copy: Option<PathBuf>,
    /// The SQLite database; `None` for PostgreSQL.
    pub database: Option<PathBuf>,
    pub key_file: PathBuf,
    /// Where the key from before is.
    pub old_key_file: PathBuf,
    /// Whether the key files are ones that the operator has named.
    pub named: bool,
}

/// Where the keys are.
enum Keys {
    /// In the home, where torii puts the new one in place itself.
    Home(Home),
    /// In files of the operator, which are only read.
    Named { old: PathBuf, new: PathBuf },
}

/// Gives the database of `setup` a new key: the one in `new_key_file`, which
/// goes with a file named by `TORII_MASTER_KEY_FILE`, or one made in the home.
pub async fn rotate(setup: Setup, new_key_file: Option<PathBuf>) -> anyhow::Result<Rotated> {
    let Setup {
        home,
        database,
        master_key_file,
        config_file: _,
    } = setup;
    home.check_absolute()?;
    let sqlite = database.is_none().then(|| home.db());
    if let Some(path) = &sqlite {
        check_there(path, "rotate")?;
    }
    // A gateway holds this lock while it runs; so does this, to its end.
    let lock = socket::bind(&home.admin_sock());
    let named = master_key_file.is_some();
    let _lock = match lock {
        Ok((_, lock)) => Some(lock),
        // With a server and named files, this home may not even be there.
        Err(SocketError::Io { .. }) if named && sqlite.is_none() => None,
        Err(error) => return Err(error.into()),
    };
    if _lock.is_some() {
        publish::remove_leftovers(&home);
    }
    let store_home = Home {
        dir: home.dir.clone(),
    };
    let keys = match (master_key_file, new_key_file) {
        (Some(old), Some(new)) => Keys::Named { old, new },
        (Some(_), None) => bail!(
            "the master key is in the file that TORII_MASTER_KEY_FILE names, which torii does \
             not change: make a new key with `torii master-key new`, keep it in a file of its \
             own, and give that with --new-key-file"
        ),
        (None, Some(_)) => bail!(
            "--new-key-file goes with TORII_MASTER_KEY_FILE, which is not set; without both, \
             torii makes the new key itself and puts it in the home"
        ),
        (None, None) => Keys::Home(home),
    };
    let old_path = match &keys {
        Keys::Home(home) => home.master_key(),
        Keys::Named { old, .. } => old.clone(),
    };
    let old = MasterKey::load(&old_path)?;
    let store = open(&store_home, database, "rotate").await?;
    let Some(check) = store.master_check().await? else {
        bail!(
            "this database does not remember its master key yet; start torii on it once, and \
             run this again"
        );
    };
    let old = match Sealer::of_database(old, &check) {
        Ok(old) => old,
        Err(old) => return finish(&store, &store_home, keys, old, &check, sqlite).await,
    };
    refuse_unopened(&store, &old).await?;
    // The new key that is there already. All that is refused is, before
    // anything is written.
    let there = match &keys {
        Keys::Home(home) => waiting(home)?,
        Keys::Named { new, .. } => Some((MasterKey::load(new)?, new.clone())),
    };
    if let Some((_, path)) = there.as_ref().filter(|(key, _)| key.is(old.key())) {
        bail!(
            "{} holds the same key that the database has now, so nothing was changed; put \
             another one there, or remove it if it is in torii's home",
            path.display()
        );
    }
    let before = store.master_check_before().await?;
    if let (Some((key, path)), Some(before)) = (&there, &before)
        && opens(key, before)
    {
        bail!(
            "{} holds the key that the database had before, so nothing was changed: what was \
             sealed with it then would open again; make one that was never in use",
            path.display()
        );
    }
    let copied = match &sqlite {
        Some(_) => Some(copy(&store, &store_home).await?),
        None => None,
    };
    let old_key_file = match &keys {
        Keys::Home(home) => handover::keep(home, old.key())?,
        Keys::Named { old, .. } => old.clone(),
    };
    let new = match there {
        Some((new, _)) => new,
        None => MasterKey::create_new(&handover::next(&store_home))?,
    };
    let new = Sealer::new(new, true);
    let value = new.check_value();
    let done = store.rotate_master_key(&value, &check, move |account, sealed| {
        let plain = old.open(account, sealed).ok()?;
        Some(new.seal(account, &plain))
    });
    let sealed = done
        .await
        .map_err(|error| failure(&error, copied.as_deref()))?;
    if let Some(path) = &sqlite {
        flush(path).context(
            "the database has its new master key, but it is not sure to be on the disk; run the \
             command again, which does the rest",
        )?;
    }
    drop(store);
    let (key_file, named) = match keys {
        Keys::Home(home) => {
            handover::take_over(&home)?;
            (home.master_key(), false)
        }
        Keys::Named { new, .. } => (new, true),
    };
    Ok(Rotated {
        sealed: Some(sealed),
        copy: copied,
        database: sqlite,
        key_file,
        old_key_file,
        named,
    })
}

/// For a key that is not the database's: a run before may have been cut off
/// after the database had its new key. `old` is the key read.
async fn finish(
    store: &Store,
    home: &Home,
    keys: Keys,
    old: MasterKey,
    check: &[u8],
    database: Option<PathBuf>,
) -> anyhow::Result<Rotated> {
    let (new, waits) = match &keys {
        Keys::Home(home) => (handover::next(home), handover::is_waiting(home)?),
        Keys::Named { new, .. } => (new.clone(), true),
    };
    if !waits || Sealer::of_database(MasterKey::load(&new)?, check).is_err() {
        let known = handover::right_key(home, store, Some(&old), check).await?;
        let known = known.map_or(String::new(), |known| format!("; {known}"));
        bail!("the master key is not the one this database was set up with{known}");
    }
    let (key_file, old_key_file, named) = match keys {
        Keys::Home(home) => {
            let kept = handover::keep(&home, &old)?;
            handover::take_over(&home)?;
            (home.master_key(), kept, false)
        }
        Keys::Named { old, new } => (new, old, true),
    };
    Ok(Rotated {
        sealed: None,
        copy: None,
        database,
        key_file,
        old_key_file,
        named,
    })
}

/// Every secret must open, or it would be lost with the old key.
async fn refuse_unopened(store: &Store, key: &Sealer) -> anyhow::Result<()> {
    let mut unopened = Vec::new();
    for account in store.list_accounts(None).await? {
        let sealed = store.account_secret(account.id).await?;
        if !sealed.is_empty() && key.open(&account, &sealed).is_err() {
            unopened.push(account.id.to_string());
        }
    }
    if unopened.is_empty() {
        return Ok(());
    }
    bail!(
        "nothing was changed, as the secrets of these accounts cannot be opened: {}; start \
         torii, give each a new secret or delete it, and run this again",
        unopened.join(", ")
    )
}

/// A copy beside the database, for the way back.
async fn copy(store: &Store, home: &Home) -> anyhow::Result<PathBuf> {
    let path = handover::free_name(home, COPY_NAME)?;
    store.copy_to(&path).await.with_context(|| {
        format!(
            "cannot copy the database to {}, so nothing was changed",
            path.display()
        )
    })?;
    Ok(path)
}

/// The new key that waits in the home already, from a run that was cut off.
fn waiting(home: &Home) -> anyhow::Result<Option<(MasterKey, PathBuf)>> {
    let (path, old) = (handover::next(home), home.master_key());
    if old.symlink_metadata().is_ok_and(|found| found.is_symlink()) {
        bail!(
            "{} is a symbolic link, which torii does not replace; name the file itself in \
             TORII_MASTER_KEY_FILE, for the service too, and give the new key with \
             --new-key-file",
            old.display()
        );
    }
    // The socket was made by this process, and a new key would be as well.
    if std::fs::metadata(&old)?.uid() != std::fs::metadata(home.admin_sock())?.uid() {
        bail!(
            "{} belongs to another user; run this as the user that torii runs as, who could \
             not read the new key otherwise",
            old.display()
        );
    }
    if handover::is_waiting(home)? {
        let waiting = MasterKey::load(&path)
            .with_context(|| format!("remove {} and run this again", path.display()))?;
        return Ok(Some((waiting, path)));
    }
    Ok(None)
}

/// The new key may take the old one's place only when the database has it for
/// good, also if the power fails. SQLite syncs its files too, but on macOS not
/// through the drive's own cache.
fn flush(database: &Path) -> std::io::Result<()> {
    let mut log = database.as_os_str().to_owned();
    log.push("-wal");
    for path in [Path::new(&log), database] {
        match std::fs::File::open(path) {
            Ok(file) => file.sync_all()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// The rotation is one transaction, so a failure has changed all or nothing.
fn failure(error: &StoreError, copy: Option<&Path>) -> anyhow::Error {
    let what = match error {
        StoreError::CommitUnanswered => format!(
            "the database may have its new master key: {error}; run the command again, which \
             finds out"
        ),
        StoreError::MasterKeyChanged => {
            "nothing was changed: the database was given another master key while this ran"
                .to_string()
        }
        _ => format!("nothing was changed: {error}"),
    };
    let copy = copy.map_or(String::new(), |path| {
        format!("; the copy made before is at {}", path.display())
    });
    anyhow::anyhow!("{what}{copy}")
}
