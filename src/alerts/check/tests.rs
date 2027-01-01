use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use axum::http::StatusCode;
use axum::routing::get;
use serde_json::Value;
use tempfile::TempDir;
use tokio::net::TcpSocket;
use tokio::task::JoinHandle;

use super::*;

const SHORT: Duration = Duration::from_millis(200);
/// Long enough on a busy machine for a server that answers.
const LONG: Duration = Duration::from_secs(20);
const HOUR: Duration = Duration::from_secs(3600);

/// 2027-01-15, 08:00:00 UTC.
fn start() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// A torii's home and the folder of its backups, and what was told.
struct Place {
    dir: TempDir,
    listen: SocketAddr,
    /// Holds the port without answering on it, until `serve`.
    port: Mutex<Option<TcpSocket>>,
}

impl Place {
    async fn new() -> Place {
        let port = TcpSocket::new_v4().unwrap();
        port.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let place = Place {
            dir: TempDir::new().unwrap(),
            listen: port.local_addr().unwrap(),
            port: Mutex::new(Some(port)),
        };
        fs::create_dir(place.backups()).unwrap();
        place.config("cat >> \"$0/told\"; echo >> \"$0/told\"");
        place
    }

    fn home(&self) -> Home {
        Home {
            dir: self.dir.path().to_path_buf(),
        }
    }

    fn backups(&self) -> PathBuf {
        self.dir.path().join("backups")
    }

    fn write(&self, config: &str) {
        fs::write(self.home().config(), config).unwrap();
    }

    /// `line` is run by a shell, with the home as `$0`.
    fn config(&self, line: &str) {
        let words = ["/bin/sh", "-c", line, self.dir.path().to_str().unwrap()];
        let command = serde_json::to_string(&words).unwrap();
        let listen = self.listen;
        self.write(&format!(
            "listen = \"{listen}\"\n[alerts]\ncommand = {command}\n"
        ));
    }

    fn backup_at(&self, name: &str) {
        let dir = self.backups().join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("gateway.db"), "x").unwrap();
    }

    async fn check(&self, now: SystemTime, patience: Duration) -> Checked {
        check(&self.home(), &self.home().config(), None, now, patience).await
    }

    async fn with_backups(&self, now: SystemTime) -> Checked {
        let (home, folder) = (self.home(), self.backups());
        check(&home, &home.config(), Some(&folder), now, LONG).await
    }

    fn told(&self) -> Vec<Value> {
        let text = fs::read_to_string(self.dir.path().join("told")).unwrap_or_default();
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// What answers on the port, until it is aborted.
    fn serve(&self, status: StatusCode, body: &'static str) -> JoinHandle<()> {
        let app = axum::Router::new().route("/readyz", get(move || async move { (status, body) }));
        let port = self.port.lock().unwrap().take();
        let listener = port.unwrap().listen(16).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() })
    }
}

#[tokio::test]
async fn torii_is_told_to_be_down_once_and_up_again() {
    let place = Place::new().await;

    let first = place.check(start(), SHORT).await;
    let second = place.check(start() + Duration::from_secs(300), SHORT).await;
    let server = place.serve(StatusCode::OK, "ready");
    let third = place.check(start() + HOUR, LONG).await;
    let fourth = place.check(start() + 2 * HOUR, LONG).await;
    server.abort();

    assert!(first.errors.is_empty(), "{first:?}");
    assert!(!third.busy && !fourth.busy, "{third:?} {fourth:?}");
    assert_eq!((first.answers, second.answers), (Some(false), Some(false)));
    assert_eq!((third.answers, fourth.answers), (Some(true), Some(true)));
    assert_eq!((first.told, second.told), (vec!["torii_down"], vec![]));
    assert_eq!((third.told, fourth.told), (vec!["torii_up"], vec![]));
    let told = place.told();
    assert_eq!(told.len(), 2, "{told:?}");
    let text = "torii does not answer. Its log may say why.";
    let expected =
        serde_json::json!({"event": "torii_down", "text": text, "time": "2027-01-15T08:00:00Z"});
    assert_eq!(told[0], expected);
}

/// As in a restart, which ends well before the time that torii has.
#[tokio::test]
async fn a_torii_that_comes_back_in_time_is_not_told() {
    let place = Place::new().await;
    let late = async {
        tokio::time::sleep(SHORT).await;
        place.serve(StatusCode::OK, "ready").abort_handle()
    };

    let (checked, server) = tokio::join!(place.check(start(), LONG), late);
    server.abort();

    assert_eq!(checked.answers, Some(true));
    assert!(place.told().is_empty());
}

#[tokio::test]
async fn one_that_stops_and_another_program_do_not_count() {
    for (status, body) in [
        (StatusCode::SERVICE_UNAVAILABLE, "stopping"),
        (StatusCode::SERVICE_UNAVAILABLE, "ready"),
        (StatusCode::OK, "zz-other"),
    ] {
        let place = Place::new().await;
        let server = place.serve(status, body);

        let checked = place.check(start(), Duration::from_secs(2)).await;
        server.abort();

        assert_eq!(checked.answers, Some(false), "{status} {body}");
    }
}

/// A broken config can be why torii is down.
#[tokio::test]
async fn a_config_that_cannot_be_read_falls_back_on_the_last_one() {
    let place = Place::new().await;
    place.write("zz-broken");
    let never = place.check(start(), SHORT).await;
    place.config("cat >> \"$0/told\"; echo >> \"$0/told\"");
    let server = place.serve(StatusCode::OK, "ready");
    place.check(start(), LONG).await;
    server.abort();
    let _ = server.await;

    place.write("zz-broken");
    let after = place.check(start() + HOUR, SHORT).await;

    assert!(
        matches!(never.errors[..], [CheckError::Config(_)]),
        "{never:?}"
    );
    assert_eq!(never.answers, None);
    assert!(
        matches!(after.errors[..], [CheckError::Remembered(_)]),
        "{after:?}"
    );
    assert_eq!(after.told, ["torii_down"]);
    for error in never.errors.iter().chain(&after.errors) {
        assert!(!error.to_string().contains("zz-broken"), "{error}");
    }
}

/// Turning alerts off in the config holds, whatever was there before.
#[tokio::test]
async fn without_a_command_or_a_port_nothing_is_looked_at() {
    let place = Place::new().await;
    place.check(start(), SHORT).await;

    place.write("");
    let no_command = place.check(start() + 48 * HOUR, SHORT).await;
    place.write("listen = \"127.0.0.1:0\"\n[alerts]\ncommand = [\"/bin/cat\"]\n");
    let no_port = place.check(start() + 48 * HOUR, SHORT).await;

    assert!(matches!(no_command.errors[..], [CheckError::NoCommand]));
    assert!(matches!(no_port.errors[..], [CheckError::NoPort]));
    // Nor is what was there before used for a config that is broken later.
    place.write("zz-broken");
    let broken = place.check(start() + 48 * HOUR, SHORT).await;
    assert!(
        matches!(broken.errors[..], [CheckError::Config(_)]),
        "{broken:?}"
    );
    assert_eq!(place.told().len(), 1);
}

#[tokio::test]
async fn what_could_not_be_told_is_told_by_the_next_check() {
    let place = Place::new().await;
    place.config("echo zz-secret; exit 3");
    let failed = place.check(start(), SHORT).await;
    place.config("cat >> \"$0/told\"; echo >> \"$0/told\"");

    let next = place.check(start() + HOUR, SHORT).await;

    assert!(failed.told.is_empty());
    let error = failed.errors[0].to_string();
    assert!(
        error.contains("torii_down was not told") && error.contains("code 3"),
        "{error}"
    );
    assert!(
        !error.contains("zz-secret") && !error.contains("/bin/sh"),
        "{error}"
    );
    assert_eq!(next.told, ["torii_down"]);
}

#[tokio::test]
async fn a_backup_that_is_missing_is_told_at_the_second_check() {
    let place = Place::new().await;
    let server = place.serve(StatusCode::OK, "ready");
    place.backup_at("torii-20270115T033000Z");
    // 26 hours after it, to the second, and then past that.
    let due = start() + 21 * HOUR + Duration::from_secs(1800);

    let fresh = place.with_backups(due).await;
    let first = place.with_backups(due + Duration::from_secs(1)).await;
    let second = place.with_backups(due + Duration::from_secs(301)).await;
    place.backup_at("torii-20270116T060000Z");
    let made = place.with_backups(due + HOUR).await;
    server.abort();

    assert!(fresh.told.is_empty() && first.told.is_empty());
    assert_eq!(
        fresh.backup.unwrap(),
        "The newest backup is from 2027-01-15 03:30 UTC."
    );
    assert_eq!(second.told, ["backup_missing"]);
    assert_eq!(made.told, ["backup_made"]);
    let text = "There is no fresh backup. The newest is from 2027-01-15 03:30 UTC.";
    assert_eq!(place.told()[0]["text"], text);
}

/// The same for the end of it. Each time the program fails once, and torii is up.
#[tokio::test]
async fn news_of_a_backup_that_could_not_be_told_come_with_the_next_check() {
    let place = Place::new().await;
    let server = place.serve(StatusCode::OK, "ready");
    place.config("[ ! -e \"$0/fails\" ] || exit 3; cat >> \"$0/told\"; echo >> \"$0/told\"");
    let fails = place.dir.path().join("fails");
    place.with_backups(start()).await;

    fs::write(&fails, "").unwrap();
    let missing_failed = place.with_backups(start() + HOUR).await;
    fs::remove_file(&fails).unwrap();
    let missing = place.with_backups(start() + HOUR).await;
    place.backup_at("torii-20270115T090000Z");
    fs::write(&fails, "").unwrap();
    let made_failed = place.with_backups(start() + 2 * HOUR).await;
    fs::remove_file(&fails).unwrap();
    let made = place.with_backups(start() + 2 * HOUR).await;
    let last = place.with_backups(start() + 2 * HOUR).await;
    server.abort();

    assert_eq!(
        (missing_failed.errors.len(), made_failed.errors.len()),
        (1, 1)
    );
    assert_eq!(missing.told, ["backup_missing"]);
    assert_eq!(made.told, ["backup_made"]);
    assert!(last.told.is_empty(), "{last:?}");
}

/// A check may be ended while the program runs, as when the Mac shuts down.
#[tokio::test]
async fn nothing_is_noted_as_told_while_the_program_runs() {
    let place = Place::new().await;
    let seen = "cp \"$0/alerts-check.json\" \"$0/while\"; cat >> \"$0/told\"; echo >> \"$0/told\"";
    place.config(seen);

    place.check(start(), SHORT).await;

    let noted = |name: &str| -> Value {
        let text = fs::read(place.dir.path().join(name)).unwrap();
        serde_json::from_slice(&text).unwrap()
    };
    assert_eq!(noted("while")["down"]["told"], Value::Null);
    assert_eq!(noted("alerts-check.json")["down"]["told"], 1_800_000_000);
}

#[tokio::test]
async fn an_empty_folder_and_one_that_is_gone_are_told_without_its_name() {
    let place = Place::new().await;
    let server = place.serve(StatusCode::OK, "ready");

    let empty = place.with_backups(start()).await;
    fs::remove_dir(place.backups()).unwrap();
    let gone = place.with_backups(start() + HOUR).await;
    server.abort();

    assert_eq!(empty.backup.unwrap(), "There is no backup in the folder.");
    assert_eq!(gone.told, ["backup_missing"]);
    let text = gone.backup.unwrap();
    assert!(
        text.starts_with("The folder of the backups cannot be read"),
        "{text}"
    );
    assert!(!text.contains('/'), "{text}");
}

#[tokio::test]
async fn two_checks_at_once_tell_it_once() {
    let place = Place::new().await;

    let (one, other) = tokio::join!(place.check(start(), SHORT), place.check(start(), SHORT));

    assert!(one.busy != other.busy, "{one:?} {other:?}");
    assert_eq!(place.told().len(), 1);
}

/// Better told at each check than not at all: a full disk ends the backups too.
#[tokio::test]
async fn it_tells_also_when_nothing_can_be_kept() {
    let place = Place::new().await;
    fs::create_dir(place.home().alerts_check()).unwrap();
    let (home, folder) = (place.home(), place.backups());

    let checked = check(&home, &home.config(), Some(&folder), start(), SHORT).await;

    assert!(
        matches!(checked.errors[..], [CheckError::Kept(_)]),
        "{checked:?}"
    );
    assert_eq!(checked.told, ["torii_down", "backup_missing"]);
}

#[tokio::test]
async fn a_look_without_the_backups_forgets_nothing_of_them() {
    let place = Place::new().await;
    let server = place.serve(StatusCode::OK, "ready");
    place.with_backups(start()).await;
    place.with_backups(start() + HOUR).await;

    place.check(start() + HOUR, LONG).await;
    let after = place.with_backups(start() + HOUR).await;
    place.backup_at("torii-20270115T090000Z");
    let made = place.with_backups(start() + 2 * HOUR).await;
    server.abort();

    assert!(after.told.is_empty(), "{after:?}");
    assert_eq!(made.told, ["backup_made"]);
}

#[tokio::test]
async fn a_folder_that_does_not_answer_is_no_backup() {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let hangs = move || {
        let _ = held.recv();
        Ok(None)
    };

    let (fresh, text) = backup(hangs, start(), SHORT).await;
    drop(release);

    assert!(!fresh);
    assert_eq!(text, "The folder of the backups cannot be read: timed out.");
}

#[test]
fn an_address_for_all_is_asked_on_this_machine() {
    for (listen, asked) in [
        ("0.0.0.0:8060", "127.0.0.1:8060"),
        ("[::]:8060", "[::1]:8060"),
        ("192.0.2.7:8060", "192.0.2.7:8060"),
    ] {
        assert_eq!(reachable(listen.parse().unwrap()), asked.parse().unwrap());
    }
}
