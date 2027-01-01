//! The files of a rotation in the home. The database and the key file cannot
//! change in one step, so the new key waits beside the old one until the
//! database has it, and whoever comes next can tell by the check value which of
//! them is the database's.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;

use crate::paths::Home;
use crate::publish;
use crate::sealer::opens;
use crate::secret::{MasterKey, SecretError};
use crate::store::{Store, StoreError};

/// The name of an old key that was kept, before the time in seconds.
pub(crate) const KEPT: &str = "master.key.before-rotate-";
pub(crate) const NEXT: &str = "master.key.new";

/// Where the new key waits.
pub(crate) fn next(home: &Home) -> PathBuf {
    home.dir.join(NEXT)
}

/// Makes sure that `old` is in the home under a name of its own, as backups
/// from before need it, and says where.
pub(crate) fn keep(home: &Home, old: &MasterKey) -> anyhow::Result<PathBuf> {
    if let Some(path) = find(home, |key| key.is(old).then_some(())) {
        return Ok(path);
    }
    let path = free_name(home, KEPT)?;
    old.write_to(&path)
        .context("cannot keep a copy of the old master key")?;
    Ok(path)
}

/// Puts the key that waits in the place of the home's.
pub(crate) fn take_over(home: &Home) -> anyhow::Result<()> {
    let path = home.master_key();
    std::fs::rename(next(home), &path)
        .and_then(|()| publish::sync_directory(&path))
        .with_context(|| {
            format!(
                "the database has the new master key, but {} could not be put in the place of \
                 {}; start torii, which tries it again",
                next(home).display(),
                path.display()
            )
        })
}

/// What is known about the right key of a database, whose check value is
/// `check`, when `key` is not it; `None` when nothing is. Said before anybody
/// thinks that the key is lost, and resets it.
pub(crate) async fn right_key(
    home: &Home,
    store: &Store,
    key: Option<&MasterKey>,
    check: &[u8],
) -> Result<Option<String>, StoreError> {
    let next = next(home);
    if MasterKey::load(&next).is_ok_and(|key| opens(&key, check)) {
        return Ok(Some(format!(
            "the right one waits in {}, as `torii master-key rotate` was cut off: start torii \
             or run that again, and it is put in its place; where TORII_MASTER_KEY_FILE names \
             the key, or master.key is gone, copy it to that path yourself",
            next.display()
        )));
    }
    if let Some(path) = find(home, |key| opens(&key, check).then_some(())) {
        return Ok(Some(format!("the right one is in {}", path.display())));
    }
    let before = store.master_check_before().await?;
    let changed = key
        .zip(before)
        .is_some_and(|(key, before)| opens(key, &before));
    Ok(changed.then(|| {
        "the key was changed with `torii master-key rotate`, and torii here still reads the old \
         one: give it the new one; if that is lost, give it a key that was never in use, and see \
         torii master-key reset"
            .to_string()
    }))
}

/// The first kept key that `fits`. One that cannot be read is passed over.
fn find(home: &Home, fits: impl Fn(MasterKey) -> Option<()>) -> Option<PathBuf> {
    let entries = std::fs::read_dir(&home.dir).ok()?;
    let mut kept: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    kept.retain(|path| is_kept(path));
    kept.sort_unstable();
    kept.into_iter()
        .find(|path| MasterKey::load(path).ok().and_then(&fits).is_some())
}

fn is_kept(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    name.is_some_and(|name| name.starts_with(KEPT))
}

/// A path in the home that is `prefix` and the present time, or the next
/// second that nothing has.
pub(crate) fn free_name(home: &Home, prefix: &str) -> anyhow::Result<PathBuf> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let seconds = now.context("the clock is set before 1970")?.as_secs();
    (seconds..)
        .map(|seconds| home.dir.join(format!("{prefix}{seconds}")))
        .find(|path| path.symlink_metadata().is_err())
        .context("there is no free name")
}

/// Whether the key that waits is there, whatever it is.
pub(crate) fn is_waiting(home: &Home) -> Result<bool, SecretError> {
    let path = next(home);
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(cause) => Err(SecretError::Io { path, cause }),
    }
}
