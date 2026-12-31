//! `torii backup`: what is in a backup, what is not, and starting from one.

mod common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{ANY_PORT, FakeUpstream, Served, TestGateway, torii, torii_serve};
use rusqlite::Connection;
use tempfile::TempDir;
use torii::Setup;
use torii::backup::{Backup, Options, backup};
use torii::limits::parse_rule;
use torii::paths::Home;
use torii::store::GroupBy;

const DAY: Duration = Duration::from_secs(86_400);

/// 2027-01-15, 08:00:00 UTC.
fn start() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn setup(home: &Path) -> Setup {
    Setup::at(Home {
        dir: home.to_path_buf(),
    })
}

fn made(home: &Path, into: &Path, options: Options, at: SystemTime) -> Backup {
    backup(&setup(home), into, options, at).unwrap()
}

fn keep(count: u32) -> Options {
    Options {
        keep: Some(count),
        ..Options::default()
    }
}

/// A gateway on SQLite with one account and one key, which has a limit.
async fn gateway() -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start_on_sqlite(&toml).await;
    gateway.account("prov", "one", "sk-marker").await;
    let key = gateway.key("caller").await;
    let rule = parse_rule("day:requests=5000").unwrap();
    gateway.store.set_key_limits(1, &[rule]).await.unwrap();
    (upstream, gateway, key)
}

async fn post(base: &str, key: &str) -> u16 {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client.post(format!("{base}/p/prov/v1/messages")).body("{}");
    let reply = request.header("x-api-key", key).send().await.unwrap();
    let status = reply.status().as_u16();
    reply.bytes().await.unwrap();
    status
}

/// A home with a database that no gateway has open.
async fn stopped_home() -> TempDir {
    let home = TempDir::new().unwrap();
    let db = home.path().join("gateway.db");
    let store = torii::store::Store::open(&db).await.unwrap();
    store.create_key("a", None).await.unwrap();
    fs::write(home.path().join("config.toml"), "# mine\n").unwrap();
    home
}

fn names(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn rows(db: &Path, table: &str) -> i64 {
    let conn = Connection::open(db).unwrap();
    let sql = format!("SELECT COUNT(*) FROM {table}");
    conn.query_row(&sql, [], |row| row.get(0)).unwrap()
}

fn run(home: &Path, args: &[&str]) -> Output {
    torii(home).args(args).output().unwrap()
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_of_a_busy_gateway_is_whole_and_holds_nobody_up() {
    let (_upstream, gateway, key) = gateway().await;
    for _ in 0..20 {
        assert_eq!(post(&gateway.base, &key).await, 200);
    }
    assert!(gateway.store.flush(Duration::from_secs(30)).await);
    let into = TempDir::new().unwrap();
    let calls = (0..4).map(|_| {
        let (base, key) = (gateway.base.clone(), key.clone());
        tokio::spawn(async move {
            for _ in 0..40 {
                assert_eq!(post(&base, &key).await, 200);
            }
        })
    });
    let calls: Vec<_> = calls.collect();

    let mut backups = Vec::new();
    for day in 0..4 {
        let (home, into) = (gateway.home.path().to_owned(), into.path().to_owned());
        let at = start() + day * DAY;
        let one = tokio::task::spawn_blocking(move || made(&home, &into, Options::default(), at));
        backups.push(one.await.unwrap());
    }
    for call in calls {
        call.await.unwrap();
    }

    let mut before = 20;
    for one in &backups {
        let db = one.dir.join("gateway.db");
        let conn = Connection::open(&db).unwrap();
        let check: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(check, "ok");
        let count = rows(&db, "ledger");
        assert!(count >= before, "{count} rows after {before}");
        before = count;
    }
    assert_eq!(backups[1].dir, into.path().join("torii-20270116T080000Z"));
}

#[tokio::test]
async fn a_backup_holds_the_database_and_the_config_for_its_owner_only() {
    let home = stopped_home().await;
    fs::write(home.path().join("master.key"), [7; 32]).unwrap();
    let into = TempDir::new().unwrap();
    let deep = into.path().join("a/b");

    let one = made(home.path(), &deep, Options::default(), start());

    assert_eq!(one.dir, deep.join("torii-20270115T080000Z"));
    assert_eq!(names(&deep), ["torii-20270115T080000Z"]);
    assert_eq!(names(&one.dir), ["config.toml", "gateway.db"]);
    assert_eq!((mode(&deep), mode(&one.dir)), (0o700, 0o700));
    for file in ["config.toml", "gateway.db"] {
        assert_eq!(mode(&one.dir.join(file)), 0o600, "{file}");
    }
    assert_eq!(rows(&one.dir.join("gateway.db"), "gateway_keys"), 1);
    let config = fs::read_to_string(one.dir.join("config.toml")).unwrap();
    assert_eq!(config, "# mine\n");
}

#[tokio::test]
async fn the_config_and_the_key_are_those_that_serve_uses() {
    let home = stopped_home().await;
    let elsewhere = TempDir::new().unwrap();
    let config = elsewhere.path().join("other.toml");
    fs::write(&config, "# other\n").unwrap();
    let key = elsewhere.path().join("other.key");
    fs::write(&key, [9; 32]).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let setup = Setup {
        config_file: Some(config),
        master_key_file: Some(key),
        ..setup(home.path())
    };
    let options = Options {
        master_key: true,
        keep: None,
    };

    let one = backup(&setup, elsewhere.path(), options, start()).unwrap();

    let read = |name: &str| fs::read(one.dir.join(name)).unwrap();
    assert_eq!(read("config.toml"), b"# other\n");
    assert_eq!(read("master.key"), [9; 32]);
    assert_eq!(mode(&one.dir.join("master.key")), 0o600);
}

#[tokio::test]
async fn a_backup_that_cannot_be_made_leaves_nothing() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    let file = into.path().join("file");
    fs::write(&file, "").unwrap();
    let nowhere = TempDir::new().unwrap();
    let with_key = Options {
        master_key: true,
        keep: Some(1),
    };
    made(home.path(), into.path(), Options::default(), start() - DAY);
    let before = names(into.path());
    let fail = |home: &Path, into: &Path, options| {
        let error = backup(&setup(home), into, options, start()).unwrap_err();
        format!("{error:#}")
    };

    let no_database = fail(nowhere.path(), into.path(), keep(1));
    assert!(
        no_database.contains("there is no database at"),
        "{no_database}"
    );
    assert!(names(nowhere.path()).is_empty(), "it made one");
    let no_key = fail(home.path(), into.path(), with_key);
    assert!(no_key.contains("master key"), "{no_key}");
    let not_a_folder = fail(home.path(), &file, keep(1));
    assert!(not_a_folder.contains("file"), "{not_a_folder}");
    let relative = fail(Path::new("home"), into.path(), keep(1));
    assert!(relative.contains("absolute"), "{relative}");
    // Neither a half one nor, though only one is to be kept, one less.
    assert_eq!(names(into.path()), before);

    made(home.path(), into.path(), Options::default(), start());
    let again = fail(home.path(), into.path(), keep(1));
    assert!(again.contains("already"), "{again}");
    assert_eq!(names(into.path()).len(), 3);
}

#[tokio::test]
async fn a_damaged_database_is_no_backup() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    // A copy without a `-wal` file, from which SQLite would mend it.
    let sound = made(home.path(), into.path(), Options::default(), start() - DAY);
    let whole = fs::read(sound.dir.join("gateway.db")).unwrap();
    let mut holed = whole.clone();
    let page = whole.len() / 2 / 4096 * 4096;
    holed[page..page + 4096].fill(0xa5);
    let foreign = TempDir::new().unwrap();
    let other = foreign.path().join("other.db");
    Connection::open(&other)
        .unwrap()
        .execute_batch("CREATE TABLE a (b)")
        .unwrap();
    let cases = [
        b"not a database, but long enough".to_vec(),
        holed,
        fs::read(other).unwrap(),
        Vec::new(),
    ];
    for (case, bytes) in cases.into_iter().enumerate() {
        let home = TempDir::new().unwrap();
        fs::write(home.path().join("gateway.db"), bytes).unwrap();

        let error = backup(&setup(home.path()), into.path(), keep(1), start());

        assert!(error.is_err(), "case {case}");
        assert_eq!(
            names(into.path()),
            ["torii-20270114T080000Z"],
            "case {case}"
        );
    }
}

/// Opening it as a gateway does would lock an older version out.
#[tokio::test]
async fn the_schema_is_left_as_it_is() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    let db = home.path().join("gateway.db");
    let conn = Connection::open(&db).unwrap();
    conn.pragma_update(None, "user_version", 3).unwrap();
    drop(conn);

    let one = made(home.path(), into.path(), Options::default(), start());

    for db in [db, one.dir.join("gateway.db")] {
        let conn = Connection::open(&db).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 3, "{}", db.display());
    }
}

#[tokio::test]
async fn only_older_backups_are_dropped_and_nothing_else() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    let at = |name: &str| into.path().join(name);
    for day in 0..4 {
        made(
            home.path(),
            into.path(),
            Options::default(),
            start() + day * DAY,
        );
    }
    let odd = [
        "torii-20200101T000000Z",
        "torii-20200102T000000Z",
        "torii-2020",
        "torii-20200103T000000Z-mine",
        "torii-20200104T000000X",
        "notes",
    ];
    for name in odd {
        fs::create_dir(at(name)).unwrap();
        fs::write(at(name).join("gateway.db"), "").unwrap();
    }
    // Of the right name, but with something of the operator's in it.
    fs::write(at(odd[0]).join("notes.txt"), "keep me").unwrap();
    fs::create_dir(at(odd[1]).join("config.toml")).unwrap();
    let target = TempDir::new().unwrap();
    fs::write(target.path().join("gateway.db"), "").unwrap();
    symlink(target.path(), at("torii-20200105T000000Z")).unwrap();
    fs::write(at("torii-20200106T000000Z"), "a file").unwrap();
    fs::create_dir(at("torii-20200107T000000Z")).unwrap();

    let last = made(home.path(), into.path(), keep(2), start() + 4 * DAY);

    assert_eq!(last.dropped.len(), 3);
    assert_eq!(last.stuck, 0);
    let mut expected: Vec<String> = odd.iter().map(|name| name.to_string()).collect();
    for name in [
        "torii-20200105T000000Z",
        "torii-20200106T000000Z",
        "torii-20200107T000000Z",
        "torii-20270118T080000Z",
        "torii-20270119T080000Z",
    ] {
        expected.push(name.to_string());
    }
    expected.sort();
    assert_eq!(names(into.path()), expected);
    assert_eq!(names(target.path()), ["gateway.db"]);
}

/// With a clock that was set back, the new one is not the newest by its name.
#[tokio::test]
async fn the_backup_just_made_is_never_dropped() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    for day in 5..8 {
        made(
            home.path(),
            into.path(),
            Options::default(),
            start() + day * DAY,
        );
    }

    let one = made(home.path(), into.path(), keep(1), start());

    assert!(one.dir.join("gateway.db").exists());
    assert_eq!(names(into.path()).len(), 1);
}

#[tokio::test]
async fn the_command_prints_where_it_is_and_what_is_missing_from_it() {
    let home = stopped_home().await;
    fs::write(home.path().join("master.key"), [7; 32]).unwrap();
    let key = home.path().join("master.key");
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let into = TempDir::new().unwrap();
    let dir = into.path().to_str().unwrap();

    let plain = run(home.path(), &["backup", dir]);

    assert!(plain.status.success(), "{}", said(&plain));
    let path = String::from_utf8(plain.stdout.clone()).unwrap();
    let path = PathBuf::from(path.trim_end());
    assert_eq!(names(&path), ["config.toml", "gateway.db"]);
    assert!(
        said(&plain).contains("the master key is not in it"),
        "{}",
        said(&plain)
    );
    std::thread::sleep(Duration::from_millis(1100));

    let whole = run(
        home.path(),
        &["backup", dir, "--with-master-key", "--keep", "1"],
    );

    assert!(whole.status.success(), "{}", said(&whole));
    assert!(
        said(&whole).contains("opens every account"),
        "{}",
        said(&whole)
    );
    assert_eq!(names(into.path()).len(), 1, "{}", said(&whole));
    assert!(!path.exists());
}

#[tokio::test]
async fn the_command_refuses_what_it_cannot_do() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    let dir = into.path().to_str().unwrap();

    let none = run(home.path(), &["backup", dir, "--keep", "0"]);
    assert_eq!(none.status.code(), Some(2), "{}", said(&none));
    let url = "postgres://torii:zz-password@127.0.0.1:1/torii";
    let server = torii(home.path())
        .args(["backup", dir])
        .env("TORII_DATABASE_URL", url)
        .output()
        .unwrap();

    assert_eq!(server.status.code(), Some(1));
    assert!(said(&server).contains("pg_dump"), "{}", said(&server));
    assert!(!said(&server).contains("zz-password"));
    assert!(names(into.path()).is_empty());
}

/// The steps of the README: a home of the backup's files and the master key.
#[tokio::test]
async fn a_gateway_starts_from_a_backup_and_its_master_key() {
    let (upstream, gateway, key) = gateway().await;
    assert_eq!(post(&gateway.base, &key).await, 200);
    assert!(gateway.store.flush(Duration::from_secs(30)).await);
    let config = format!(
        "{ANY_PORT}\n[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    fs::write(gateway.home.path().join("config.toml"), config).unwrap();
    let into = TempDir::new().unwrap();
    let one = made(
        gateway.home.path(),
        into.path(),
        Options::default(),
        start(),
    );
    let back = TempDir::new().unwrap();
    for name in ["gateway.db", "config.toml"] {
        fs::copy(one.dir.join(name), back.path().join(name)).unwrap();
    }

    let wrong = torii(back.path()).arg("serve").output().unwrap();
    assert!(!wrong.status.success());
    assert!(said(&wrong).contains("master key"), "{}", said(&wrong));
    let right = gateway.home.path().join("master.key");
    fs::copy(right, back.path().join("master.key")).unwrap();
    let served = Served::start(&mut torii_serve(back.path()));

    assert_eq!(post(&format!("http://{}", served.address), &key).await, 200);
    let seen = upstream.seen();
    assert_eq!(seen.last().unwrap().values("x-api-key"), ["sk-marker"]);
    let store = torii::store::Store::open(&back.path().join("gateway.db")).await;
    let store = store.unwrap();
    let limits = store.key_limits(1).await.unwrap();
    assert_eq!(limits, [parse_rule("day:requests=5000").unwrap()]);
    let usage = store.report(GroupBy::Key, UNIX_EPOCH).await.unwrap();
    assert!(usage[0].totals.requests >= 1);
}

/// As a kill or a shutdown leaves it. It may hold a master key.
#[tokio::test]
async fn what_a_killed_backup_left_goes_with_a_later_one() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    let left = |day: &str, tail: &str, files: &[&str]| {
        let name = format!(".torii-{day}T080000Z.tmp-{tail}");
        fs::create_dir(into.path().join(&name)).unwrap();
        for file in files {
            fs::write(into.path().join(&name).join(file), "").unwrap();
        }
        name
    };
    let random = "0123456789abcdef0123456789abcdef";
    left("20270113", random, &["gateway.db", "gateway.db-journal"]);
    left("20270112", random, &["gateway.db", "master.key"]);
    left("20270111", random, &[]);
    let mut stay = [
        // Perhaps still being made.
        left("20270115", random, &["gateway.db"]),
        left("20270110", random, &["gateway.db", "notes.txt"]),
        left("20270109", "mine", &["gateway.db"]),
    ];

    let one = made(
        home.path(),
        into.path(),
        Options::default(),
        start() + DAY / 24,
    );

    stay.sort();
    let mut expected = stay.to_vec();
    expected.push("torii-20270115T090000Z".to_string());
    assert_eq!(names(into.path()), expected);
    assert_eq!(one.dropped.len(), 0, "they were no backups");
}

/// `serve` does not start then either. With `--keep` the backups that have the
/// config would go one by one.
#[tokio::test]
async fn a_config_that_is_named_must_be_there() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    let setup = Setup {
        config_file: Some(home.path().join("zz-gone.toml")),
        ..setup(home.path())
    };

    let error = backup(&setup, into.path(), keep(1), start()).unwrap_err();

    let error = format!("{error:#}");
    assert!(error.contains("TORII_CONFIG_FILE"), "{error}");
    assert!(!error.contains("zz-gone"), "{error}");
    assert!(names(into.path()).is_empty());
}

/// The Finder puts it into a folder that was looked at.
#[tokio::test]
async fn a_backup_that_was_looked_at_in_the_finder_is_dropped_too() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    let old = made(home.path(), into.path(), Options::default(), start());
    fs::write(old.dir.join(".DS_Store"), "").unwrap();

    let new = made(home.path(), into.path(), keep(1), start() + DAY);

    assert_eq!(new.dropped, [old.dir]);
    assert_eq!(names(into.path()), ["torii-20270116T080000Z"]);
}

/// There somebody else could put a link to another folder, such as the home, in
/// the place of an old backup just before its files are deleted.
#[tokio::test]
async fn nothing_is_deleted_where_others_may_write() {
    let home = stopped_home().await;
    let into = TempDir::new().unwrap();
    let old = made(home.path(), into.path(), Options::default(), start());
    let cut = ".torii-20270101T080000Z.tmp-0123456789abcdef0123456789abcdef";
    fs::create_dir(into.path().join(cut)).unwrap();
    let dir = into.path().to_str().unwrap();

    for mode in [0o770, 0o707, 0o1777] {
        fs::set_permissions(into.path(), fs::Permissions::from_mode(mode)).unwrap();
        let at = start() + DAY + Duration::from_secs(mode.into());
        let one = made(home.path(), into.path(), keep(1), at);
        assert!(one.shared && one.dropped.is_empty(), "{mode:o}");
        fs::remove_dir_all(one.dir).unwrap();
    }
    let told = run(home.path(), &["backup", dir, "--keep", "1"]);

    assert!(told.status.success(), "{}", said(&told));
    assert!(said(&told).contains("chmod go-w"), "{}", said(&told));
    assert!(old.dir.exists() && into.path().join(cut).exists());
    fs::set_permissions(into.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let one = made(home.path(), into.path(), keep(1), start() + 9000 * DAY);
    assert!(!one.shared);
    assert_eq!(names(into.path()).len(), 1);
}

/// Who may write to a folder above can put another in the place of this one,
/// unless the folder is sticky, as `/tmp` is. A link does not hide that.
#[tokio::test]
async fn nothing_is_deleted_where_others_may_write_to_a_folder_above() {
    let home = stopped_home().await;
    let top = TempDir::new().unwrap();
    let above = top.path().join("above");
    let into = above.join("backups");
    made(home.path(), &into, Options::default(), start());
    let link = top.path().join("link");
    symlink(&into, &link).unwrap();
    let allow = |mode| fs::set_permissions(&above, fs::Permissions::from_mode(mode)).unwrap();

    allow(0o777);
    let one = made(home.path(), &into, keep(1), start() + DAY);
    assert!(one.shared && one.dropped.is_empty());
    let one = made(home.path(), &link, keep(1), start() + 2 * DAY);
    assert!(one.shared && one.dropped.is_empty());

    allow(0o1777);
    let one = made(home.path(), &link, keep(1), start() + 3 * DAY);
    assert!(!one.shared);
    assert_eq!(one.dropped.len(), 3);
    assert_eq!(names(&into), ["torii-20270118T080000Z"]);
    assert!(one.dropped[0].starts_with(&link), "as it was named");
}
