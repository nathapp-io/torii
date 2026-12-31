//! A copy of what a gateway keeps, made while it runs or while it does not. It
//! is made under another name and gets its own only when it is whole.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, bail};

use crate::Setup;
use crate::calendar::rfc3339;
use crate::secret::MasterKey;
use crate::store::{copy_database, is_sound};

const DATABASE: &str = "gateway.db";
const CONFIG: &str = "config.toml";
const MASTER_KEY: &str = "master.key";
const PREFIX: &str = "torii-";

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Also the key that opens the accounts' secrets.
    pub master_key: bool,
    /// How many backups to keep, this one among them; all when absent.
    pub keep: Option<u32>,
}

#[derive(Debug)]
pub struct Backup {
    pub dir: PathBuf,
    /// Whether there was a config file to copy.
    pub config: bool,
    /// The older ones that were deleted, and how many could not be.
    pub dropped: Vec<PathBuf>,
    pub stuck: usize,
}

/// Makes a folder in `into`, named by the time `now`, with the database, the
/// config and, if asked for, the master key of `setup`. When it fails, nothing
/// of it is left and no older backup is touched.
pub fn backup(
    setup: &Setup,
    into: &Path,
    options: Options,
    now: SystemTime,
) -> anyhow::Result<Backup> {
    setup.home.check_absolute()?;
    if setup.database.is_some() {
        bail!(
            "the database is a PostgreSQL server; copy it with its own tools, for example with \
             `pg_dump`, and copy the config and the master key beside it"
        );
    }
    let database = setup.home.db();
    let there = database.try_exists();
    if !there.with_context(|| format!("cannot look for {}", database.display()))? {
        bail!("there is no database at {}", database.display());
    }
    private_directory(into, true)
        .and_then(|()| fs::read_dir(into).map(drop))
        .with_context(|| format!("cannot use the folder {}", into.display()))?;
    let dir = into.join(name_at(now));
    if dir.symlink_metadata().is_ok() {
        bail!("{} is there already", dir.display());
    }
    let work = into.join(format!(
        ".{}.tmp-{:032x}",
        name_at(now),
        rand::random::<u128>()
    ));
    let made = fill(setup, &work, options).and_then(|config| {
        fs::rename(&work, &dir).with_context(|| format!("cannot make {}", dir.display()))?;
        Ok(config)
    });
    let config = match made {
        Ok(config) => config,
        Err(error) => {
            // Its name is random, so all in it is of this run. It may not have
            // come to be.
            let _ = fs::remove_dir_all(&work);
            return Err(error);
        }
    };
    sync(into)?;
    let (dropped, stuck) = match options.keep {
        Some(keep) => drop_older(into, &dir, keep)?,
        None => (Vec::new(), 0),
    };
    Ok(Backup {
        dir,
        config,
        dropped,
        stuck,
    })
}

/// Puts everything into the new folder `work`. Returns whether there was a
/// config.
fn fill(setup: &Setup, work: &Path, options: Options) -> anyhow::Result<bool> {
    private_directory(work, false)
        .with_context(|| format!("cannot make a folder in {}", parent(work).display()))?;
    let copy = work.join(DATABASE);
    // SQLite fills a file that is empty, and leaves its mode as it is.
    private_file(&copy)?;
    copy_database(&setup.home.db(), &copy).context("cannot copy the database")?;
    if !is_sound(&copy).context("cannot read the copy of the database")? {
        bail!("the copy of the database is damaged or not one of torii's, so it was not kept");
    }
    sync(&copy)?;
    let config = setup
        .config_file
        .clone()
        .unwrap_or_else(|| setup.home.config());
    let has_config = config.try_exists().context("cannot look for the config")?;
    if has_config {
        copy_file(&config, &work.join(CONFIG)).context("cannot copy the config")?;
    }
    if options.master_key {
        let key = setup
            .master_key_file
            .clone()
            .unwrap_or_else(|| setup.home.master_key());
        // Read as `serve` does, so that what is copied is a key.
        MasterKey::load(&key).context("cannot copy the master key")?;
        copy_file(&key, &work.join(MASTER_KEY)).context("cannot copy the master key")?;
    }
    sync(work)?;
    Ok(has_config)
}

/// Deletes the oldest backups in `into` until `keep` are left. `new` is never
/// one of them, whatever its name says of its age.
fn drop_older(into: &Path, new: &Path, keep: u32) -> anyhow::Result<(Vec<PathBuf>, usize)> {
    let entries = fs::read_dir(into).context("cannot look for older backups")?;
    let mut older: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path != new && is_backup(path))
        .collect();
    // The names sort by time.
    older.sort_unstable_by(|one, other| other.cmp(one));
    let kept = usize::try_from(keep).unwrap_or(usize::MAX).max(1) - 1;
    let (mut dropped, mut stuck) = (Vec::new(), 0);
    for path in older.into_iter().skip(kept) {
        match remove(&path) {
            Ok(()) => dropped.push(path),
            Err(_) => stuck += 1,
        }
    }
    Ok((dropped, stuck))
}

/// Whether `path` is a folder that `backup` made and that holds nothing else.
fn is_backup(path: &Path) -> bool {
    let named = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_name);
    // Of the link itself, if it is one.
    let folder = path.symlink_metadata().is_ok_and(|found| found.is_dir());
    named && folder && holds_only_ours(path).unwrap_or(false)
}

fn holds_only_ours(path: &Path) -> std::io::Result<bool> {
    let mut database = false;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let ours = [DATABASE, CONFIG, MASTER_KEY]
            .iter()
            .any(|own| name == *own);
        if !ours || !entry.file_type()?.is_file() {
            return Ok(false);
        }
        database |= name == DATABASE;
    }
    Ok(database)
}

/// File by file: a folder into which something came meanwhile stays.
fn remove(path: &Path) -> std::io::Result<()> {
    for name in [CONFIG, MASTER_KEY, DATABASE] {
        match fs::remove_file(path.join(name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    fs::remove_dir(path)
}

/// `torii-20270115T080000Z`, in UTC.
fn name_at(at: SystemTime) -> String {
    format!("{PREFIX}{}", rfc3339(at).replace(['-', ':'], ""))
}

fn is_name(name: &str) -> bool {
    let Some(time) = name.strip_prefix(PREFIX) else {
        return false;
    };
    let digit = |b: u8| b.is_ascii_digit();
    time.len() == 16
        && time.bytes().enumerate().all(|(at, b)| match at {
            8 => b == b'T',
            15 => b == b'Z',
            _ => digit(b),
        })
}

fn private_directory(path: &Path, with_parents: bool) -> std::io::Result<()> {
    DirBuilder::new()
        .recursive(with_parents)
        .mode(0o700)
        .create(path)
}

fn private_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut source = File::open(from)?;
    let mut copy = private_file(to)?;
    std::io::copy(&mut source, &mut copy)?;
    copy.sync_all()
}

/// So that it is on disk. A file system that cannot do that for a folder says
/// so, which is no failure of the backup.
fn sync(path: &Path) -> std::io::Result<()> {
    let synced = File::open(path)?.sync_all();
    match synced {
        Err(_) if path.is_dir() => Ok(()),
        synced => synced,
    }
}

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}
