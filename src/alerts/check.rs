//! Telling that torii itself is down, or that there is no fresh backup: a look
//! from outside, by a process that ends after it.

mod known;

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::run::{Fault, run};
use super::{Alert, WITHIN};
use crate::calendar::{brief, rfc3339};
use crate::config::{Config, ConfigError};
use crate::paths::Home;
use known::{Kept, Known, News, Target, Trouble};

/// How long torii may take to answer, so that a restart is not told.
pub(crate) const PATIENCE: Duration = Duration::from_secs(30);
const PAUSE: Duration = Duration::from_secs(1);
/// For one of the questions within that time.
const ANSWER: Duration = Duration::from_secs(5);
/// A daily backup that is older than this is missing.
const FRESH: Duration = Duration::from_secs(26 * 3600);
/// How long the folder of the backups may take to answer, as one on another
/// machine may not do at all.
const LISTED: Duration = Duration::from_secs(30);
const DOWN: &str = "torii does not answer. Its log may say why.";
/// A Mac that was asleep makes up for a backup when it wakes, which takes a while.
const CHECKS_OF_BACKUP: u32 = 2;

/// No error repeats a value of the config.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CheckError {
    #[error("there is no command for alerts: set `command` under [alerts] in the config")]
    NoCommand,
    #[error("`listen` has port 0 in the config, so there is no port to ask")]
    NoPort,
    #[error("{0}")]
    Config(ConfigError),
    #[error("{0}; the command and the address of the last check are used")]
    Remembered(ConfigError),
    #[error("{event} was not told: {fault}")]
    Told { event: &'static str, fault: Fault },
    #[error("the alerts that were told cannot be kept, so they may be told again: {0}")]
    Kept(ErrorKind),
}

/// What a check found.
#[derive(Debug, Default)]
pub(crate) struct Checked {
    /// Nothing was looked at, as another check is under way.
    pub busy: bool,
    /// `None` when it was not asked.
    pub answers: Option<bool>,
    /// What there is to say of the backups, when they were asked for.
    pub backup: Option<String>,
    pub told: Vec<&'static str>,
    pub errors: Vec<CheckError>,
}

/// Looks once, and tells what is new. torii has `patience` to answer.
pub(crate) async fn check(
    home: &Home,
    config: &Path,
    backups: Option<&Path>,
    now: SystemTime,
    patience: Duration,
) -> Checked {
    let mut checked = Checked::default();
    let mut kept = match Kept::open(&home.alerts_check()) {
        Err(error) if error.kind() == ErrorKind::WouldBlock => {
            checked.busy = true;
            return checked;
        }
        kept => kept.map_err(|error| error.kind()),
    };
    let mut known = kept.as_ref().map(Kept::known).unwrap_or_default();
    match target(config) {
        Ok(target) => known.target = Some(target),
        Err(CheckError::Config(error)) if known.target.is_some() => {
            checked.errors.push(CheckError::Remembered(error));
        }
        Err(error) => {
            // Without a command there are no alerts, also once the config breaks.
            if !matches!(error, CheckError::Config(_)) {
                save(&mut kept, &Known::default(), &mut checked);
            }
            checked.errors.push(error);
            return checked;
        }
    }
    let Some(target) = known.target.clone() else {
        return checked;
    };
    let mut look = Look {
        kept,
        known,
        checked,
        now,
    };

    let up = answers(target.listen, patience).await;
    look.checked.answers = Some(up);
    let bad = Alert::new("torii_down", DOWN.to_string());
    let over = Alert::new("torii_up", "torii answers again.".to_string());
    look.settle(
        &target,
        |known| &mut known.down,
        (!up).then_some(bad),
        over,
        1,
    )
    .await;

    if let Some(folder) = backups.map(Path::to_path_buf) {
        let newest = move || crate::backup::newest(&folder, now);
        let (fresh, text) = backup(newest, now, LISTED).await;
        look.checked.backup = Some(text.clone());
        let bad = Alert::new("backup_missing", text);
        let over = Alert::new("backup_made", "There is a fresh backup again.".to_string());
        let bad = (!fresh).then_some(bad);
        look.settle(
            &target,
            |known| &mut known.backup,
            bad,
            over,
            CHECKS_OF_BACKUP,
        )
        .await;
    }
    look.checked
}

/// What a check goes by, and what it has found so far.
struct Look {
    kept: Result<Kept, ErrorKind>,
    known: Known,
    checked: Checked,
    now: SystemTime,
}

impl Look {
    /// Tells `bad`, if there is such trouble and it was there in `checks` checks
    /// in a row, or `over` once it is gone. It is noted as told only when it was,
    /// so that else the next check tries again.
    async fn settle(
        &mut self,
        target: &Target,
        of: fn(&mut Known) -> &mut Trouble,
        bad: Option<Alert>,
        over: Alert,
        checks: u32,
    ) {
        let seconds = self.now.duration_since(UNIX_EPOCH).unwrap_or_default();
        let (there, seconds) = (bad.is_some(), seconds.as_secs());
        let before = *of(&mut self.known);
        let (mut after, mut news) = before.step(there, checks, seconds);
        *of(&mut self.known) = after.untold(before);
        if !save(&mut self.kept, &self.known, &mut self.checked) {
            // The next check will not know of this one: what is wrong is told by
            // each then, and what is well by none.
            (after, news) = before.step(there, 1, seconds);
            news = news.filter(|news| *news == News::There);
        }
        let alert = match news {
            Some(News::There) => bad,
            Some(News::Over) => Some(over),
            None => None,
        };
        let Some(mut alert) = alert else {
            return;
        };
        let event = alert.event;
        alert.time = rfc3339(self.now);
        let input = serde_json::to_vec(&alert).unwrap_or_default();
        if let Err(fault) = run(&target.command, &input, WITHIN).await {
            self.checked.errors.push(CheckError::Told { event, fault });
            return;
        }
        self.checked.told.push(event);
        *of(&mut self.known) = after;
        save(&mut self.kept, &self.known, &mut self.checked);
    }
}

/// Returns whether the next check will know it. Says once why not.
fn save(kept: &mut Result<Kept, ErrorKind>, known: &Known, checked: &mut Checked) -> bool {
    let saved = match kept {
        Ok(kept) => kept.keep(known).map_err(|error| error.kind()),
        Err(kind) => Err(*kind),
    };
    let said = |errors: &[CheckError]| errors.iter().any(|e| matches!(e, CheckError::Kept(_)));
    if let Err(kind) = saved
        && !said(&checked.errors)
    {
        checked.errors.push(CheckError::Kept(kind));
    }
    saved.is_ok()
}

/// What is run and who is asked, by the config.
fn target(config: &Path) -> Result<Target, CheckError> {
    let config = Config::load(config).map_err(CheckError::Config)?;
    let command = config.alerts.command.ok_or(CheckError::NoCommand)?;
    if config.listen.port() == 0 {
        return Err(CheckError::NoPort);
    }
    Ok(Target {
        command,
        listen: config.listen,
    })
}

/// Whether torii serves, which it may come to only within `patience`.
async fn answers(listen: SocketAddr, patience: Duration) -> bool {
    // torii needs the same client, and does not start without it.
    let Ok(client) = crate::http_client() else {
        return false;
    };
    let ask = async {
        let url = format!("http://{}/readyz", reachable(listen));
        while !is_ready(&client, &url).await {
            tokio::time::sleep(PAUSE).await;
        }
    };
    tokio::time::timeout(patience, ask).await.is_ok()
}

/// Another program on the port may answer too, but not with that.
async fn is_ready(client: &reqwest::Client, url: &str) -> bool {
    let Ok(mut reply) = client.get(url).timeout(ANSWER).send().await else {
        return false;
    };
    let first = reply.chunk().await;
    reply.status() == 200 && matches!(first, Ok(Some(body)) if body == "ready")
}

/// An address that stands for all of the machine's cannot be asked everywhere.
fn reachable(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

/// Whether there is a fresh backup, and what to say of it, by what `newest` finds
/// in the folder. The folder is not named.
async fn backup(
    newest: impl FnOnce() -> std::io::Result<Option<SystemTime>> + Send + 'static,
    now: SystemTime,
    within: Duration,
) -> (bool, String) {
    let listed = tokio::time::timeout(within, tokio::task::spawn_blocking(newest)).await;
    let newest = match listed {
        Ok(Ok(Ok(newest))) => Ok(newest),
        Ok(Ok(Err(error))) => Err(error.kind()),
        Ok(Err(_)) => Err(ErrorKind::Other),
        Err(_) => Err(ErrorKind::TimedOut),
    };
    let newest = match newest {
        Ok(newest) => newest,
        Err(kind) => {
            let text = format!("The folder of the backups cannot be read: {kind}.");
            return (false, text);
        }
    };
    let Some(newest) = newest else {
        return (false, "There is no backup in the folder.".to_string());
    };
    let fresh = now.duration_since(newest).is_ok_and(|age| age <= FRESH);
    let at = brief(&rfc3339(newest), &rfc3339(now));
    let text = match fresh {
        true => format!("The newest backup is from {at}."),
        false => format!("There is no fresh backup. The newest is from {at}."),
    };
    (fresh, text)
}

#[cfg(test)]
mod tests;
