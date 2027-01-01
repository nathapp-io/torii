//! For a lost master key: the database takes the key at hand, and the secrets
//! that key cannot open are thrown away. Everything else is kept. It destroys
//! data, so whatever leaves a doubt refuses.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;

use crate::Setup;
use crate::admin;
use crate::master;
use crate::paths::Home;
use crate::publish;
use crate::sealer::Sealer;
use crate::secret::{MasterKey, SHORTEST_SEALED, SecretError};
use crate::store::{Account, PgTarget, Reset, Store, StoreError};

const DISCARDED: &str = "secret discarded by a master key reset";
pub(crate) const COPY_NAME: &str = "gateway.db.before-reset-";

/// Where the key a reset gives the database came from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// The file named by `TORII_MASTER_KEY_FILE`.
    Named,
    Home,
    /// There was none in the home; a reset that is done has written one.
    New,
}

/// What a reset found and, when `done`, did. It holds no key and no secret.
pub struct Outcome {
    /// The accounts that need a new secret: those without one the key opens.
    pub accounts: Vec<Account>,
    /// Those of them that had a secret, which is what a reset discards.
    pub losing: Vec<i64>,
    /// How many secrets the key opens; a reset keeps them.
    pub kept: usize,
    /// The copy of a SQLite database made before the reset.
    pub copy: Option<PathBuf>,
    pub done: bool,
    /// The stored check value was too short to be sealed data.
    pub damaged: bool,
    /// Whether the key has been changed by a rotation before.
    pub rotated: bool,
    /// The SQLite database; `None` for PostgreSQL.
    pub database: Option<PathBuf>,
    pub key_file: PathBuf,
    pub key_source: KeySource,
}

/// Gives the database of `setup` the key of `setup`, discarding the secrets
/// that key does not open, if `discard` says so; else only says what that would
/// lose. Refused while the key is the database's own.
pub async fn reset(setup: Setup, discard: bool) -> anyhow::Result<Outcome> {
    let Setup {
        home,
        database,
        master_key_file,
        config_file: _,
    } = setup;
    if home.check_absolute().is_err() {
        anyhow::bail!(
            "home directory {} is not an absolute path; set TORII_HOME to the full path of the \
             home the service uses",
            home.dir.display()
        );
    }
    let sqlite = database.is_none().then(|| home.db());
    if let Some(path) = &sqlite {
        check_there(path, "reset")?;
    }
    // A gateway holds this lock while it runs; so does this, to its end.
    let _lock = match &sqlite {
        Some(_) => Some(admin::socket::bind(&home.admin_sock())?.1),
        None => None,
    };
    let named = master_key_file.is_some();
    let (key_file, key) = master::for_reset(&home, master_key_file, sqlite.is_none())?;
    let key_source = match (named, &key) {
        (true, _) => KeySource::Named,
        (false, Some(_)) => KeySource::Home,
        (false, None) => KeySource::New,
    };
    let store = open(&home, database, "reset").await?;
    // A database whose secrets were tied to their accounts keeps that.
    let tied = store.secrets_tied().await?;
    let key = key.map(|key| Sealer::new(key, tied));
    let found = Found::read(&store, key.as_ref()).await?;
    found.refuse_the_right_key()?;
    if let Some(check) = &found.check {
        let key = key.as_ref().map(Sealer::key);
        if let Some(known) = master::handover::right_key(&home, &store, key, check).await? {
            anyhow::bail!("nothing was reset: {known}");
        }
    }
    let mut outcome = Outcome {
        damaged: found
            .check
            .as_ref()
            .is_some_and(|check| check.len() < SHORTEST_SEALED),
        accounts: found.accounts,
        losing: found.losing,
        kept: found.kept,
        copy: None,
        done: false,
        rotated: tied,
        database: sqlite,
        key_file,
        key_source,
    };
    if !discard {
        return Ok(outcome);
    }
    // Files are written under the lock, which on SQLite is held already. On a
    // server a gateway of this home may run beside the reset.
    match &outcome.database {
        Some(_) => publish::remove_leftovers(&home),
        None => {
            if let Ok(_held) = admin::socket::bind(&home.admin_sock()) {
                publish::remove_leftovers(&home);
            }
        }
    }
    if outcome.database.is_some() {
        outcome.copy = Some(copy(&store, &home).await?);
    }
    // Every failure from here on names what is left in the home.
    // Whether a new key file is there, and if so whether it is whole.
    let mut written = None;
    let changed = async {
        let key = match key {
            Some(key) => key,
            // Not loaded if one has appeared: it has not been judged.
            None => MasterKey::create_new(&outcome.key_file)
                .map(|key| Sealer::new(key, tied))
                .inspect_err(|error| {
                    // It may be there although making it failed.
                    if let SecretError::Io { cause, .. } = error {
                        written = publish::placed(cause);
                    }
                })?,
        };
        written = (outcome.key_source == KeySource::New).then_some(true);
        let sealed = key.check_value();
        let opens = move |account: &Account, secret: &[u8]| key.open(account, secret).is_ok();
        let done = store.reset_master_key(&sealed, found.check.as_deref(), DISCARDED, opens);
        anyhow::Ok(done.await?)
    };
    let Reset { cleared, kept } = match changed.await {
        Ok(done) => done,
        Err(error) => return Err(failure(error, &outcome, written)),
    };
    let had_secret = cleared.iter().filter(|cleared| cleared.had_secret);
    outcome.losing = had_secret.map(|cleared| cleared.account.id).collect();
    outcome.accounts = cleared.into_iter().map(|cleared| cleared.account).collect();
    outcome.kept = kept;
    outcome.done = true;
    Ok(outcome)
}

/// Refuses a SQLite database that may not be the one meant. `what` is what is
/// to be done with it.
pub(crate) fn check_there(path: &Path, what: &str) -> anyhow::Result<()> {
    let cannot_look = || format!("cannot look for {}", path.display());
    if path
        .symlink_metadata()
        .is_ok_and(|found| found.is_symlink())
    {
        anyhow::bail!(
            "{} is a symbolic link; stop torii, and put the database itself, with its -wal and \
             -shm files, in this home in place of the link",
            path.display()
        );
    }
    // Opening would make one, in a home that may have been named by mistake.
    if !path.try_exists().with_context(cannot_look)? {
        anyhow::bail!(
            "there is no database at {}; there is nothing to {what}",
            path.display()
        );
    }
    Ok(())
}

pub(crate) async fn open(
    home: &Home,
    database: Option<PgTarget>,
    what: &str,
) -> anyhow::Result<Store> {
    let store = match database {
        Some(target) => Store::connect_existing(target).await,
        None => Store::open(&home.db()).await,
    };
    match store {
        Err(StoreError::NoTables) => anyhow::bail!(
            "the database holds none of torii's tables, so there is nothing to {what}; check \
             that TORII_DATABASE_URL and the other TORII_ variables are those the service runs \
             with"
        ),
        store => store.context("cannot open the database"),
    }
}

/// What the database holds, as the key at hand sees it.
struct Found {
    accounts: Vec<Account>,
    losing: Vec<i64>,
    kept: usize,
    check: Option<Vec<u8>>,
    opens_check: bool,
}

impl Found {
    async fn read(store: &Store, key: Option<&Sealer>) -> Result<Found, StoreError> {
        let (mut accounts, mut losing, mut kept) = (Vec::new(), Vec::new(), 0);
        for account in store.list_accounts(None).await? {
            let sealed = store.account_secret(account.id).await?;
            if !sealed.is_empty() && key.is_some_and(|key| key.open(&account, &sealed).is_ok()) {
                kept += 1;
                continue;
            }
            if !sealed.is_empty() {
                losing.push(account.id);
            }
            accounts.push(account);
        }
        let check = store.master_check().await?;
        // Whatever it holds: only its own key opens it.
        let opens_check = key
            .zip(check.as_deref())
            .is_some_and(|(key, check)| key.opens(check));
        Ok(Found {
            accounts,
            losing,
            kept,
            check,
            opens_check,
        })
    }

    /// The key is the database's if it opens the check value, or, where there
    /// is none, any secret.
    fn refuse_the_right_key(&self) -> anyhow::Result<()> {
        let right = match self.check {
            Some(_) => self.opens_check,
            None => self.kept > 0,
        };
        if !right {
            return Ok(());
        }
        let others = match self.losing.is_empty() {
            true => "",
            false => {
                "; `torii account replace` gives an account whose secret cannot be opened a new \
                 one, and `torii account login` signs in again to a ChatGPT account"
            }
        };
        anyhow::bail!(
            "this master key is the right one for this database; there is nothing to reset{others}"
        )
    }
}

/// A copy beside the database, named after the present time.
async fn copy(store: &Store, home: &Home) -> anyhow::Result<PathBuf> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let seconds = now.context("the clock is set before 1970")?.as_secs();
    let path = home.db().with_file_name(format!("{COPY_NAME}{seconds}"));
    let made = store.copy_to(&path).await;
    made.with_context(|| {
        format!(
            "cannot copy the database to {}, so it was not reset",
            path.display()
        )
    })?;
    Ok(path)
}

/// The reset is one transaction, so a failure has changed all of it or nothing;
/// a copy and a new key file are there either way.
fn failure(error: anyhow::Error, outcome: &Outcome, written: Option<bool>) -> anyhow::Error {
    let what = match error.downcast_ref::<StoreError>() {
        Some(StoreError::CommitUnanswered) => format!(
            "the reset may have happened: {error}; run the command again, which says that there \
             is nothing to reset if it did"
        ),
        Some(StoreError::MasterKeyChanged) => {
            "cannot reset the database: its check value changed while this ran".to_string()
        }
        _ => format!("cannot reset the database: {error:#}"),
    };
    let copy = match &outcome.copy {
        Some(path) => format!("; the copy made before is at {}", path.display()),
        None => String::new(),
    };
    let at = outcome.key_file.display();
    let key = match written {
        Some(true) => {
            format!("; the new master key at {at} stays, and the command can be run again")
        }
        Some(false) => {
            format!("; remove the incomplete file at {at} before the command is run again")
        }
        None => String::new(),
    };
    anyhow::anyhow!("{what}{copy}{key}")
}
