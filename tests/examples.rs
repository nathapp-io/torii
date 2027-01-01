//! The example deployments: their configs, and the script that replaces the
//! instances behind them.

#[path = "examples/alerts.rs"]
mod alerts;
#[path = "examples/compose.rs"]
mod compose;
#[path = "examples/kubernetes.rs"]
mod kubernetes;
#[path = "examples/launchd.rs"]
mod launchd;

use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

use torii::config::Config;

/// Stands in for `systemctl restart torii@<instance>`: reads the version the
/// instance's link names and marks the instance not ready when the version is
/// marked broken, or fails when it is marked as failing to start.
const SYSTEMCTL: &str = r#"#!/bin/sh
if [ "$1" != restart ]; then
    echo "systemctl stand-in: unexpected arguments: $*" >&2
    exit 2
fi
name=${2#torii@}
name=${name%.service}
echo "restart $name" >> "$STANDINS/calls"
target=$(readlink "$TORII_ROOT/$name")
version=${target##*/}
if [ -e "$TORII_ROOT/versions/$version/fails" ]; then
    exit 1
fi
if [ -e "$TORII_ROOT/versions/$version/broken" ]; then
    : > "$STANDINS/$name.not-ready"
else
    rm -f "$STANDINS/$name.not-ready"
fi
if [ ! -e "$STANDINS/restarted-$name" ]; then
    : > "$STANDINS/restarted-$name"
fi
exit 0
"#;

/// Stands in for `curl`: it answers for one instance's `/readyz` with the
/// status code the markers name, 200 when they name none, and writes the code
/// out when the arguments ask for it. As curl does, `--fail` exits 22 on a
/// status of 400 or more and says nothing of a 204 or a redirect.
const CURL: &str = r#"#!/bin/sh
name=
fail=
write_out=
for arg in "$@"; do
    case "$arg" in
        --fail|-f) fail=yes ;;
        --silent|-s|--output|-o|--write-out|-w|--max-time|-m|/dev/null|2) ;;
        http://127.0.0.1:8071/readyz) name=a ;;
        http://127.0.0.1:8072/readyz) name=b ;;
        '%{http_code}') write_out=yes ;;
        *)
            echo "curl stand-in: unexpected arguments: $*" >&2
            exit 2
            ;;
    esac
done
if [ -z "$name" ]; then
    echo "curl stand-in: no instance named: $*" >&2
    exit 2
fi
if [ -e "$STANDINS/$name.refused" ]; then
    exit 7
fi
status=200
if [ -e "$STANDINS/$name.not-ready" ]; then
    status=503
elif [ -e "$STANDINS/$name.status" ]; then
    status=$(cat "$STANDINS/$name.status")
fi
if [ -n "$fail" ] && [ "$status" -ge 400 ]; then
    exit 22
fi
if [ -z "$write_out" ]; then
    exit 0
fi
if [ "$status" = 200 ] && [ ! -e "$STANDINS/ready-$name" ]; then
    : > "$STANDINS/ready-$name"
fi
printf '%s' "$status"
exit 0
"#;

/// A `TORII_ROOT` with the given versions installed, the links `a` and `b` on
/// the first of them, and stand-ins for `systemctl` and `curl` on the `PATH`.
struct Example {
    root: tempfile::TempDir,
    standins: tempfile::TempDir,
    bin: tempfile::TempDir,
}

impl Example {
    fn new(old: &str, versions: &[&str]) -> Example {
        let root = tempfile::TempDir::new().unwrap();
        let standins = tempfile::TempDir::new().unwrap();
        let bin = tempfile::TempDir::new().unwrap();
        for version in versions {
            let dir = root.path().join("versions").join(version);
            fs::create_dir_all(&dir).unwrap();
            // The stand-ins never run it.
            fs::write(dir.join("torii"), b"#!/bin/sh\n").unwrap();
        }
        for name in ["a", "b"] {
            symlink(format!("versions/{old}"), root.path().join(name)).unwrap();
        }
        script(&bin.path().join("systemctl"), SYSTEMCTL);
        script(&bin.path().join("curl"), CURL);
        Example {
            root,
            standins,
            bin,
        }
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.bin.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/deploy/systemd/replace.sh"
        ));
        command
            .args(args)
            .env("PATH", path)
            .env("TORII_ROOT", self.root.path())
            .env("STANDINS", self.standins.path());
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().unwrap()
    }

    /// Where an instance's link points, as `readlink` prints it.
    fn link(&self, name: &str) -> String {
        fs::read_link(self.root.path().join(name))
            .unwrap()
            .display()
            .to_string()
    }

    fn mark_not_ready(&self, name: &str) {
        self.marker(&format!("{name}.not-ready"));
    }

    fn mark_refused(&self, name: &str) {
        self.marker(&format!("{name}.refused"));
    }

    /// Makes the instance answer `/readyz` with a status code of its own.
    fn mark_status(&self, name: &str, code: &str) {
        fs::write(self.standins.path().join(format!("{name}.status")), code).unwrap();
    }

    fn mark_broken(&self, version: &str) {
        self.version_marker(version, "broken");
    }

    fn mark_restart_fails(&self, version: &str) {
        self.version_marker(version, "fails");
    }

    fn version_marker(&self, version: &str, marker: &str) {
        let path = self.root.path().join("versions").join(version).join(marker);
        fs::write(path, b"").unwrap();
    }

    fn marker(&self, name: &str) {
        fs::write(self.standins.path().join(name), b"").unwrap();
    }

    /// The restarts the stand-in was asked for, in order.
    fn restarts(&self) -> Vec<String> {
        fs::read_to_string(self.standins.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// When a marker file was first touched.
    fn touched(&self, name: &str) -> SystemTime {
        fs::metadata(self.standins.path().join(name))
            .unwrap()
            .modified()
            .unwrap()
    }
}

/// Writes an executable script, from a process of its own. The tests run side by
/// side in one process: a child that another test starts while this one has the
/// script open for writing inherits the open file for a moment, and Linux then
/// refuses to run the script ("Text file busy").
fn script(path: &Path, body: &str) {
    let mut writer = Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = writer.stdin.take().unwrap();
    stdin.write_all(body.as_bytes()).unwrap();
    drop(stdin);
    let status = writer.wait().unwrap();
    assert!(status.success(), "cannot write {}", path.display());
}

/// A file of the repository, named from its root.
fn repository_file(path: &str) -> String {
    let full: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    fs::read_to_string(&full)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", full.display()))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn systemd_example_config_has_the_stopping_waits() {
    let config = Config::parse(&repository_file("deploy/systemd/torii.toml")).unwrap();

    assert_eq!(config.stop.wait, Duration::from_secs(10));
    assert_eq!(config.stop.finish, Duration::from_secs(3600));
    assert_eq!(config.listen.to_string(), "127.0.0.1:8071");
    assert!(
        config
            .trusted_proxies
            .contains("127.0.0.1".parse().unwrap())
    );
}

#[test]
fn systemd_example_proxy_checks_readiness_and_never_resends() {
    let proxy = repository_file("deploy/systemd/haproxy.cfg");

    // GET /readyz every second, out after 1 failure and in after 2 successes.
    assert!(
        proxy.contains("http-check send meth GET uri /readyz"),
        "{proxy}"
    );
    assert!(proxy.contains("http-check expect status 200"), "{proxy}");
    for name in ["a", "b"] {
        let server = proxy
            .lines()
            .find(|line| line.trim_start().starts_with(&format!("server {name} ")))
            .unwrap_or_else(|| panic!("no server {name}: {proxy}"));
        assert!(server.contains("inter 1s fall 1 rise 2"), "{server}");
    }
    // A request is never retried and never sent to the second instance.
    assert!(proxy.contains("retries 0"), "{proxy}");
    assert!(proxy.contains("no option redispatch"), "{proxy}");
    // Any X-Forwarded-For the caller sent is replaced by the caller's address.
    assert!(
        proxy.contains("http-request set-header X-Forwarded-For %[src]"),
        "{proxy}"
    );
    // A key a caller put in the query by mistake must not reach the proxy's log.
    assert!(!proxy.contains("option httplog"), "{proxy}");
    let format = proxy
        .lines()
        .find(|line| line.trim_start().starts_with("log-format "))
        .unwrap_or_else(|| panic!("no log-format: {proxy}"));
    let fields: Vec<_> = format.split([' ', '/', '"', ':']).collect();
    for field in ["%r", "%{+Q}r", "%HU", "%HP", "%HPO", "%HQ", "%hr", "%hrl"] {
        assert!(!fields.contains(&field), "{field} in {format}");
    }
    assert!(!format.contains("%["), "{format}");
    // A silent stream may last an hour: the stream timeouts are an hour.
    assert!(proxy.contains("timeout server 1h"), "{proxy}");
    assert!(proxy.contains("timeout tunnel 1h"), "{proxy}");
    // No connection to torii is held idle past torii's 120 seconds.
    assert!(proxy.contains("option http-server-close"), "{proxy}");
}

#[test]
fn systemd_example_unit_names_its_config_and_restarts_without_a_limit() {
    let unit = repository_file("deploy/systemd/torii@.service");

    assert!(
        unit.contains("Environment=TORII_CONFIG_FILE=/etc/torii/%i.toml"),
        "{unit}"
    );
    assert!(
        unit.contains("Environment=TORII_HOME=/var/lib/torii-%i"),
        "{unit}"
    );
    assert!(
        unit.contains("Environment=TORII_MASTER_KEY_FILE=/etc/torii/master.key"),
        "{unit}"
    );
    assert!(
        unit.contains("Environment=TORII_DATABASE_URL_FILE=/etc/torii/database-url"),
        "{unit}"
    );
    assert!(
        unit.contains("ExecStart=/opt/torii/%i/torii serve"),
        "{unit}"
    );
    assert!(unit.contains("StartLimitIntervalSec=0"), "{unit}");
    assert!(unit.contains("TimeoutStopSec=3700"), "{unit}");
    assert!(unit.contains("Restart=always"), "{unit}");
    // Enough for the most connections torii takes at once, 4096: a quarter.
    assert!(unit.contains("LimitNOFILE=16384"), "{unit}");
    // What it writes is its own, and a crash leaves no secrets behind.
    for line in ["UMask=0077", "LimitCORE=0", "ProtectSystem=strict"] {
        assert!(unit.lines().any(|found| found == line), "{line}: {unit}");
    }
}

#[test]
fn replace_switches_both_links_to_the_new_version() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);

    let ran = example.run(&["0.2.0"], &[("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(example.link("a"), "versions/0.2.0");
    assert_eq!(example.link("b"), "versions/0.2.0");
    assert_eq!(example.restarts(), ["restart a", "restart b"]);
    let stdout = text(&ran.stdout);
    assert!(stdout.contains("a: ready on 0.2.0"), "{stdout}");
    assert!(stdout.contains("b: ready on 0.2.0"), "{stdout}");
}

#[test]
fn replace_changes_nothing_when_the_other_instance_is_not_ready() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
    example.mark_not_ready("b");

    let ran = example.run(&["0.2.0"], &[("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert_eq!(example.link("b"), "versions/0.1.0");
    assert!(example.restarts().is_empty(), "{:?}", example.restarts());
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("b"), "{stderr}");
    assert!(stderr.contains("not ready"), "{stderr}");
}

#[test]
fn replace_changes_nothing_when_the_other_instance_refuses_the_connection() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
    example.mark_refused("b");

    let ran = example.run(&["0.2.0"], &[("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert!(example.restarts().is_empty(), "{:?}", example.restarts());
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("b is not ready"), "{stderr}");
}

/// Only 200 is ready: the proxy takes an instance in on no other status, so a
/// 204 or a redirect of the other instance must change nothing.
#[test]
fn replace_changes_nothing_when_the_other_instance_answers_other_than_200() {
    for code in ["204", "302"] {
        let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
        example.mark_status("b", code);

        let ran = example.run(&["0.2.0"], &[("SETTLE_SECS", "0")]);

        assert_eq!(ran.status.code(), Some(1), "{code}: {}", text(&ran.stderr));
        assert_eq!(example.link("a"), "versions/0.1.0", "{code}");
        assert_eq!(example.link("b"), "versions/0.1.0", "{code}");
        assert!(
            example.restarts().is_empty(),
            "{code}: {:?}",
            example.restarts()
        );
        let stderr = text(&ran.stderr);
        assert!(stderr.contains("b is not ready"), "{code}: {stderr}");
    }
}

/// An instance that answers 204 after its restart is no more ready than one
/// that answers nothing, and is put back.
#[test]
fn replace_returns_to_the_old_version_when_the_new_answers_204() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
    example.mark_status("a", "204");

    let ran = example.run(&["0.2.0"], &[("READY_SECS", "1"), ("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert_eq!(example.link("b"), "versions/0.1.0");
    assert_eq!(example.restarts(), ["restart a", "restart a"]);
    // It never answered 200 again, so nothing may say it was put back.
    let stdout = text(&ran.stdout);
    assert!(stdout.contains("a: putting 0.1.0 back"), "{stdout}");
    assert!(!stdout.contains("back on"), "{stdout}");
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("not ready on 0.1.0 either"), "{stderr}");
    assert!(!stderr.contains("back on"), "{stderr}");
}

#[test]
fn replace_returns_to_the_old_version_when_the_new_is_not_ready() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
    example.mark_broken("0.2.0");

    let ran = example.run(&["0.2.0"], &[("READY_SECS", "1"), ("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert_eq!(example.link("b"), "versions/0.1.0");
    assert_eq!(example.restarts(), ["restart a", "restart a"]);
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("0.2.0"), "{stderr}");
    assert!(stderr.contains("back on 0.1.0"), "{stderr}");
}

#[test]
fn replace_does_not_restart_b_after_a_failed_a() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
    example.mark_broken("0.2.0");

    let ran = example.run(&["0.2.0"], &[("READY_SECS", "1"), ("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1));
    assert!(
        !example.restarts().contains(&"restart b".to_string()),
        "{:?}",
        example.restarts()
    );
    assert_eq!(example.link("b"), "versions/0.1.0");
}

#[test]
fn replace_settles_after_a_is_ready() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);

    let ran = example.run(&["0.2.0"], &[("READY_SECS", "5"), ("SETTLE_SECS", "2")]);

    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    let ready = example.touched("ready-a");
    let restarted = example.touched("restarted-b");
    let settled = restarted
        .duration_since(ready)
        .expect("b was restarted before a was ready");
    assert!(
        settled >= Duration::from_millis(1900),
        "only {settled:?} between a being ready and the restart of b"
    );
}

#[test]
fn replace_refuses_a_version_without_a_directory() {
    let example = Example::new("0.1.0", &["0.1.0"]);

    let ran = example.run(&["0.2.0"], &[("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert_eq!(example.link("b"), "versions/0.1.0");
    assert!(example.restarts().is_empty(), "{:?}", example.restarts());
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("0.2.0"), "{stderr}");
}

#[test]
fn replace_changes_nothing_while_another_runs() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
    let lock = example.root.path().join(".replace.lock");
    fs::create_dir(&lock).unwrap();

    let ran = example.run(&["0.2.0"], &[("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("another replace.sh"), "{stderr}");
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert!(example.restarts().is_empty());
    assert!(lock.exists(), "the lock of the other was removed");

    fs::remove_dir(&lock).unwrap();
    let ran = example.run(&["0.2.0"], &[("SETTLE_SECS", "0")]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(!lock.exists(), "its own lock was left");
}

/// A version is the name of a directory in `versions`, never a way out of it.
#[test]
fn replace_refuses_a_version_that_is_a_path() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);

    for version in ["../versions/0.2.0", "0.2.0/", "..", ".", "/", "0.2.0 x"] {
        let ran = example.run(&[version], &[("SETTLE_SECS", "0")]);
        assert_eq!(ran.status.code(), Some(2), "{version}");
        let stderr = text(&ran.stderr);
        assert!(stderr.contains("usage: replace.sh <version>"), "{stderr}");
    }
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert!(example.restarts().is_empty());
}

#[test]
fn replace_without_an_argument_exits_two_with_usage() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);

    let none = example.run(&[], &[]);
    let too_many = example.run(&["0.2.0", "extra"], &[]);

    for ran in [&none, &too_many] {
        assert_eq!(ran.status.code(), Some(2), "{}", text(&ran.stderr));
        let stderr = text(&ran.stderr);
        assert!(stderr.contains("usage: replace.sh <version>"), "{stderr}");
        assert!(ran.stdout.is_empty(), "{}", text(&ran.stdout));
    }
    assert!(example.restarts().is_empty());
}

/// The process of the new version may still run after a restart that failed, and
/// be ready by then: that says nothing of the old version.
#[test]
fn replace_does_not_report_the_old_version_when_its_restart_fails() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
    example.mark_restart_fails("0.2.0");
    example.mark_restart_fails("0.1.0");

    let ran = example.run(&["0.2.0"], &[("READY_SECS", "1"), ("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert_eq!(example.restarts(), ["restart a", "restart a"]);
    let stdout = text(&ran.stdout);
    assert!(!stdout.contains("ready on"), "{stdout}");
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("restart on 0.1.0 failed too"), "{stderr}");
    assert!(!stderr.contains("back on"), "{stderr}");
}

#[test]
fn replace_returns_to_the_old_version_when_the_restart_fails() {
    let example = Example::new("0.1.0", &["0.1.0", "0.2.0"]);
    example.mark_restart_fails("0.2.0");

    let ran = example.run(&["0.2.0"], &[("READY_SECS", "1"), ("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    assert_eq!(example.link("a"), "versions/0.1.0");
    assert_eq!(example.restarts(), ["restart a", "restart a"]);
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("back on 0.1.0"), "{stderr}");
}
