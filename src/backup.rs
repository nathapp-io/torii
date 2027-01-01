//! A copy of what a gateway keeps, made while it runs or while it does not. It
//! is made under another name and gets its own only when it is whole.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};

use crate::Setup;
use crate::calendar::{days_from_date, rfc3339};
use crate::sealer::Sealer;
use crate::secret::MasterKey;
use crate::shared::{OTHERS_WRITE, open_above};
use crate::store::{check_value, copy_database, is_sound};

const DATABASE: &str = "gateway.db";
const CONFIG: &str = "config.toml";
const MASTER_KEY: &str = "master.key";
/// Between the name and the random part of a folder that is being filled.
const WORK: &str = ".tmp-";
const PREFIX: &str = "torii-";
/// What a backup's folder may hold. The Finder leaves a file of its own in a
/// folder it shows.
const FILES: [&str; 4] = [CONFIG, MASTER_KEY, ".DS_Store", DATABASE];
/// What SQLite may have beside a copy that is being made.
const SIDE_FILES: [&str; 3] = ["gateway.db-journal", "gateway.db-wal", "gateway.db-shm"];
/// When the folder of a backup that has not come to an end is given up on.
const CUT_SHORT: Duration = Duration::from_secs(12 * 3600);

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
    /// Whether others may write to the folder, so that nothing was deleted.
    pub shared: bool,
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
        ".{}{WORK}{:032x}",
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
    // Without links, which could come to lead elsewhere.
    let real = into
        .canonicalize()
        .context("cannot look at the folder of the backups")?;
    let shared = is_shared(&real, &dir)?;
    if !shared {
        drop_cut_short(&real, now);
    }
    let (dropped, stuck) = match options.keep {
        Some(keep) if !shared => drop_older(&real, &dir, keep)?,
        _ => (Vec::new(), 0),
    };
    Ok(Backup {
        // As the caller named the folder.
        dropped: dropped
            .iter()
            .filter_map(|path| Some(into.join(path.file_name()?)))
            .collect(),
        dir,
        config,
        stuck,
        shared,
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
    if !has_config && setup.config_file.is_some() {
        bail!("the config file named by TORII_CONFIG_FILE is not there");
    }
    if has_config {
        copy_file(&config, &work.join(CONFIG)).context("cannot copy the config")?;
    }
    if options.master_key {
        let key = setup
            .master_key_file
            .clone()
            .unwrap_or_else(|| setup.home.master_key());
        // Read as `serve` does, so that what is copied is a key.
        let copied = work.join(MASTER_KEY);
        MasterKey::load(&key).context("cannot copy the master key")?;
        copy_file(&key, &copied).context("cannot copy the master key")?;
        // A rotation may have come between the two, or been cut off.
        let check = check_value(&copy).context("cannot read the copy of the database")?;
        let key = MasterKey::load(&copied).context("cannot copy the master key")?;
        if check.is_some_and(|check| Sealer::of_database(key, &check).is_err()) {
            bail!(
                "the master key is not the one of the database, so the backup was not kept; start \
                 torii, which says more, and try again"
            );
        }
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
        .filter(|path| path.file_name() != new.file_name() && is_backup(path))
        .collect();
    // The names sort by time.
    older.sort_unstable_by(|one, other| other.cmp(one));
    let kept = usize::try_from(keep).unwrap_or(usize::MAX).max(1) - 1;
    let (mut dropped, mut stuck) = (Vec::new(), 0);
    for path in older.into_iter().skip(kept) {
        match remove(&path, &FILES) {
            Ok(()) => dropped.push(path),
            Err(_) => stuck += 1,
        }
    }
    Ok((dropped, stuck))
}

/// Whether anybody but root and the user who made `new` in it may change what is
/// in `into`, or put another folder in its place. They could put a link where an
/// old backup is while it is deleted, and the files of another folder would go.
/// `into` is a path without links.
fn is_shared(into: &Path, new: &Path) -> anyhow::Result<bool> {
    let look = || -> std::io::Result<bool> {
        let user = fs::metadata(new)?.uid();
        let folder = fs::symlink_metadata(into)?;
        if folder.uid() != user || folder.mode() & OTHERS_WRITE != 0 {
            return Ok(true);
        }
        open_above(into, user)
    };
    look().context("cannot look at the folder of the backups")
}

/// Deletes what backups left in `into` that were killed, as a master key may be
/// in it. No trouble with that is one of the new backup.
fn drop_cut_short(into: &Path, now: SystemTime) {
    let Some(before) = now.checked_sub(CUT_SHORT).map(name_at) else {
        return;
    };
    let files = [FILES.as_slice(), &SIDE_FILES].concat();
    for entry in fs::read_dir(into).into_iter().flatten().flatten() {
        let path = entry.path();
        // The names sort by time.
        let old = name_of(&path)
            .and_then(work_name)
            .is_some_and(|name| name < before.as_str());
        if old && holds_only(&path, &files) {
            let _ = remove(&path, &files);
        }
    }
}

/// The name that the folder called `name` would have got when whole.
fn work_name(name: &str) -> Option<&str> {
    let (name, random) = name.strip_prefix('.')?.split_once(WORK)?;
    let random = random.len() == 32 && random.bytes().all(|b| b.is_ascii_hexdigit());
    (random && is_name(name)).then_some(name)
}

/// Whether `path` is a folder that `backup` made and that holds nothing else.
fn is_backup(path: &Path) -> bool {
    name_of(path).is_some_and(is_name) && path.join(DATABASE).exists() && holds_only(path, &FILES)
}

fn name_of(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}

/// Whether `path` is a folder, not a link to one, with no more than `files`.
fn holds_only(path: &Path, files: &[&str]) -> bool {
    let look = || -> std::io::Result<bool> {
        if !path.symlink_metadata()?.is_dir() {
            return Ok(false);
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let name = entry.file_name();
            if !files.iter().any(|own| name == *own) || !entry.file_type()?.is_file() {
                return Ok(false);
            }
        }
        Ok(true)
    };
    look().unwrap_or(false)
}

/// File by file: a folder into which something came meanwhile stays.
fn remove(path: &Path, files: &[&str]) -> std::io::Result<()> {
    for name in files {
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

/// The time in such a name; `None` for one that no clock shows.
fn time_of(name: &str) -> Option<SystemTime> {
    let time = name.strip_prefix(PREFIX).filter(|_| is_name(name))?;
    let number = |from: usize, to: usize| time.get(from..to)?.parse::<u64>().ok();
    let days = days_from_date(number(0, 4)?, number(4, 6)?, number(6, 8)?)?;
    let (hour, minute, second) = (number(9, 11)?, number(11, 13)?, number(13, 15)?);
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// When the newest whole backup in `folder` was made, leaving out those from
/// after `now`: a clock that was ahead once would hide that there are no more.
pub(crate) fn newest(folder: &Path, now: SystemTime) -> std::io::Result<Option<SystemTime>> {
    let mut newest = None;
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let made = name_of(&path).and_then(time_of);
        if made > newest && made <= Some(now) && path.join(DATABASE).is_file() {
            newest = made;
        }
    }
    Ok(newest)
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

#[cfg(test)]
mod tests;
