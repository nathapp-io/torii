//! The Docker Compose example: its configs and its script.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use torii::config::Config;

use super::{repository_file, script, text};

/// A file of the compose example, named from the repository root.
fn compose_file(name: &str) -> String {
    repository_file(&format!("deploy/compose/{name}"))
}

/// Stands in for `docker`: it answers as `docker compose` of the example and as
/// `docker inspect` do, and recreates a service with the image Compose would
/// pick, an exported variable winning over the `.env` file of the project. The
/// image a service is made from is kept where `inspect` reads it.
const DOCKER: &str = r#"#!/bin/sh
set -eu
if [ "$1" = inspect ]; then
    cat "$STANDINS/image-$4"
    if [ "$3" = '{{.Config.Image}} {{.Image}}' ]; then
        printf ' %s\n' "$(cat "$STANDINS/id-$4")"
    fi
    exit 0
fi
if [ "$1" = image ] && [ "$2" = inspect ]; then
    cat "$STANDINS/tag-$5"
    exit 0
fi
if [ "$1" != compose ]; then
    echo "docker stand-in: unexpected arguments: $*" >&2
    exit 2
fi
shift
dir=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --project-directory) dir=$2; shift 2 ;;
        -f) shift 2 ;;
        *) break ;;
    esac
done
verb=$1
shift
case "$verb" in
    exec)
        printf 'HTTP/1.1 200 OK\r\n\r\n'
        ;;
    ps)
        for service in "$@"; do :; done
        printf '%s\n' "$service"
        ;;
    up)
        touch "$STANDINS/recreated"
        for service in "$@"; do :; done
        case "$service" in
            torii-a) var=TORII_A_IMAGE ;;
            torii-b) var=TORII_B_IMAGE ;;
            *) echo "docker stand-in: unexpected service: $service" >&2; exit 2 ;;
        esac
        image=$(printenv "$var" || true)
        if [ -z "$image" ]; then
            image=$(sed -n "s/^$var=//p" "$dir/.env" | tail -n 1)
        fi
        if [ -z "$image" ]; then
            echo "docker stand-in: no image for $service" >&2
            exit 1
        fi
        printf '%s' "$image" > "$STANDINS/image-$service"
        cat "$STANDINS/tag-$image" > "$STANDINS/id-$service"
        if [ -e "$STANDINS/retag-on-rollback" ] && [ "$image" = torii:0.1.0 ]; then
            printf 'sha256:changed' > "$STANDINS/id-$service"
        fi
        if [ -e "$STANDINS/stale" ]; then
            printf '%s' "torii:stale" > "$STANDINS/image-$service"
        fi
        if [ -e "$STANDINS/stale-once" ]; then
            printf '%s' "torii:stale" > "$STANDINS/image-$service"
            if [ -e "$STANDINS/retag-before-rollback" ]; then
                printf 'sha256:changed' > "$STANDINS/tag-torii:0.1.0"
            fi
            rm -f "$STANDINS/stale-once"
        fi
        ;;
    *)
        echo "docker stand-in: unexpected compose command: $verb" >&2
        exit 2
        ;;
esac
"#;

/// A directory with the script, a compose file it never reads, an `.env` with
/// both images, and a `docker` stand-in on the `PATH`.
struct ComposeExample {
    example: tempfile::TempDir,
    standins: tempfile::TempDir,
    bin: tempfile::TempDir,
}

impl ComposeExample {
    fn new() -> ComposeExample {
        let example = tempfile::TempDir::new().unwrap();
        let standins = tempfile::TempDir::new().unwrap();
        let bin = tempfile::TempDir::new().unwrap();
        script(
            &example.path().join("replace.sh"),
            &compose_file("replace.sh"),
        );
        fs::write(example.path().join("compose.yaml"), "").unwrap();
        fs::write(
            example.path().join(".env"),
            "TORII_A_IMAGE=torii:0.1.0\nTORII_B_IMAGE=torii:0.1.0\n",
        )
        .unwrap();
        script(&bin.path().join("docker"), DOCKER);
        for service in ["torii-a", "torii-b"] {
            fs::write(
                standins.path().join(format!("image-{service}")),
                "torii:0.1.0",
            )
            .unwrap();
            fs::write(standins.path().join(format!("id-{service}")), "sha256:old").unwrap();
        }
        fs::write(standins.path().join("tag-torii:0.1.0"), "sha256:old").unwrap();
        fs::write(standins.path().join("tag-torii:0.2.0"), "sha256:new").unwrap();
        ComposeExample {
            example,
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
        let mut command = Command::new(self.example.path().join("replace.sh"));
        command
            .args(args)
            .env("PATH", path)
            .env("STANDINS", self.standins.path());
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().unwrap()
    }

    fn env_file(&self) -> String {
        fs::read_to_string(self.example.path().join(".env")).unwrap()
    }

    /// The image the stand-in made the service's container from.
    fn image_of(&self, service: &str) -> String {
        fs::read_to_string(self.standins.path().join(format!("image-{service}"))).unwrap()
    }

    /// Makes the stand-in keep an image other than the one it was asked for,
    /// on every recreation.
    fn mark_stale(&self) {
        fs::write(self.standins.path().join("stale"), b"").unwrap();
    }

    /// Makes the stand-in keep an image other than the one it was asked for,
    /// on the next recreation only.
    fn mark_stale_once(&self) {
        fs::write(self.standins.path().join("stale-once"), b"").unwrap();
    }
}

#[test]
fn compose_example_config_has_the_stopping_waits() {
    let config = Config::parse(&compose_file("config/torii.toml")).unwrap();

    assert_eq!(config.stop.wait, Duration::from_secs(10));
    assert_eq!(config.stop.finish, Duration::from_secs(3600));
    assert_eq!(config.listen.to_string(), "0.0.0.0:8060");
    assert!(
        config
            .trusted_proxies
            .contains("10.87.0.13".parse().unwrap())
    );
}

#[test]
fn compose_example_proxy_checks_readiness_and_never_resends() {
    let proxy = compose_file("haproxy.cfg");

    // GET /readyz every second, out after 1 failure and in after 2 successes.
    assert!(
        proxy.contains("http-check send meth GET uri /readyz"),
        "{proxy}"
    );
    assert!(proxy.contains("http-check expect status 200"), "{proxy}");
    for (name, address) in [("a", "10.87.0.11:8060"), ("b", "10.87.0.12:8060")] {
        let server = proxy
            .lines()
            .find(|line| line.trim_start().starts_with(&format!("server {name} ")))
            .unwrap_or_else(|| panic!("no server {name}: {proxy}"));
        assert!(server.contains("inter 1s fall 1 rise 2"), "{server}");
        assert!(server.contains(address), "{server}");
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
    // A silent stream may last an hour, and callers' idle connections 60 s.
    assert!(proxy.contains("timeout server 1h"), "{proxy}");
    assert!(proxy.contains("timeout tunnel 1h"), "{proxy}");
    assert!(proxy.contains("timeout http-keep-alive 60s"), "{proxy}");
    // No connection to torii is held idle past torii's 120 seconds.
    assert!(proxy.contains("option http-server-close"), "{proxy}");
}

#[test]
fn compose_example_publishes_only_the_proxy_and_the_ui_on_loopback() {
    let compose = compose_file("compose.yaml");

    for service in ["db:", "torii-a:", "torii-b:", "proxy:"] {
        assert!(compose.contains(&format!("  {service}")), "{compose}");
    }
    assert_eq!(compose.matches("ports:").count(), 2, "{compose}");
    assert!(compose.contains("\"127.0.0.1:8060:8060\""), "{compose}");
    assert!(compose.contains("\"127.0.0.1:8061:8061\""), "{compose}");
    // Every service has a fixed address, and the torii services share the
    // config and the two files of the host, read-only.
    for address in ["10.87.0.10", "10.87.0.11", "10.87.0.12", "10.87.0.13"] {
        assert!(compose.contains(address), "{address} is not in {compose}");
    }
    // The directory, not the file: a file replaced by a rename would stay the
    // old one in the containers, and `torii reload` would go on reading it.
    assert!(compose.contains("TORII_CONFIG_FILE: /etc/torii/config/torii.toml"));
    assert_eq!(
        compose.matches("- ./config:/etc/torii/config:ro").count(),
        2
    );
    assert!(!compose.contains("torii.toml:/"), "{compose}");
    assert!(compose.contains("TORII_MASTER_KEY_FILE: /etc/torii/master.key"));
    assert!(compose.contains("TORII_DATABASE_URL_FILE: /etc/torii/database-url"));
    assert!(compose.contains("TORII_DATABASE_ALLOW_PLAINTEXT: \"true\""));
    for file in ["master.key", "database-url"] {
        let mount = format!(
            "source: ./{file}\n        target: /etc/torii/{file}\n        read_only: true\n        \
             bind:\n          create_host_path: false\n"
        );
        assert_eq!(compose.matches(&mount).count(), 2, "{file}: {compose}");
    }
    assert!(compose.contains("stop_grace_period: 3700s"), "{compose}");

    let env = compose_file("example.env");
    assert!(env.contains("TORII_A_IMAGE="), "{env}");
    assert!(env.contains("TORII_B_IMAGE="), "{env}");
}

#[test]
fn compose_replace_refuses_drift_before_recreating_either_instance() {
    for (file, value) in [
        ("image-torii-a", "torii:other"),
        ("image-torii-b", "torii:other"),
        ("tag-torii:0.1.0", "sha256:changed"),
    ] {
        let example = ComposeExample::new();
        let before = example.env_file();
        fs::write(example.standins.path().join(file), value).unwrap();

        let ran = example.run(&["torii:0.2.0"], &[("SETTLE_SECS", "0")]);

        assert_eq!(ran.status.code(), Some(1), "{file}: {}", text(&ran.stderr));
        assert_eq!(example.env_file(), before);
        assert!(!example.standins.path().join("recreated").exists());
    }
}

#[test]
fn compose_replace_refuses_to_restart_on_a_tag_that_moved_during_the_upgrade() {
    let example = ComposeExample::new();
    example.mark_stale_once();
    fs::write(example.standins.path().join("retag-before-rollback"), "").unwrap();

    let ran = example.run(&["torii:0.2.0"], &[("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1));
    assert_eq!(example.image_of("torii-a"), "torii:stale");
    assert_eq!(example.image_of("torii-b"), "torii:0.1.0");
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("was not restored"), "{stderr}");
}

#[test]
fn compose_replace_does_not_claim_recovery_when_the_tag_moves_during_rollback() {
    let example = ComposeExample::new();
    example.mark_stale_once();
    fs::write(example.standins.path().join("retag-on-rollback"), "").unwrap();

    let ran = example.run(&["torii:0.2.0"], &[("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1));
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("was not restored"), "{stderr}");
    assert!(!stderr.contains("back on"), "{stderr}");
    assert!(!text(&ran.stdout).contains("ready on torii:0.1.0"));
}

/// An exported image variable wins over `.env` in Compose, so the script must
/// clear both, or it recreates the old image and reports an upgrade it did not
/// make.
#[test]
fn compose_replace_ignores_an_exported_image() {
    let example = ComposeExample::new();

    let ran = example.run(
        &["torii:0.2.0"],
        &[
            ("SETTLE_SECS", "0"),
            ("TORII_A_IMAGE", "torii:exported"),
            ("TORII_B_IMAGE", "torii:exported"),
        ],
    );

    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert_eq!(example.image_of("torii-a"), "torii:0.2.0");
    assert_eq!(example.image_of("torii-b"), "torii:0.2.0");
    let env = example.env_file();
    assert!(env.contains("TORII_A_IMAGE=torii:0.2.0"), "{env}");
    assert!(env.contains("TORII_B_IMAGE=torii:0.2.0"), "{env}");
    let stdout = text(&ran.stdout);
    assert!(stdout.contains("a: ready on torii:0.2.0"), "{stdout}");
    assert!(stdout.contains("b: ready on torii:0.2.0"), "{stdout}");
}

/// Ready is not enough: a container made from another image is not reported as
/// the new version, and the script puts the image it had back.
#[test]
fn compose_replace_does_not_report_an_image_it_did_not_get() {
    let example = ComposeExample::new();
    example.mark_stale();

    let ran = example.run(
        &["torii:0.2.0"],
        &[("READY_SECS", "1"), ("SETTLE_SECS", "1")],
    );

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    let stdout = text(&ran.stdout);
    assert!(!stdout.contains("ready on torii:0.2.0"), "{stdout}");
    // Ready after the rollback is not the image put back either: the stand-in
    // keeps the stale image, so the old image is not reported as restored.
    assert!(!stdout.contains("ready on torii:0.1.0"), "{stdout}");
    assert!(!stdout.contains("back on"), "{stdout}");
    assert!(stdout.contains("a: putting torii:0.1.0 back"), "{stdout}");
    assert_eq!(example.image_of("torii-a"), "torii:stale");
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("torii:stale"), "{stderr}");
    assert!(stderr.contains("was not restored"), "{stderr}");
    assert!(example.env_file().contains("TORII_A_IMAGE=torii:0.1.0"));
}

/// A rollback that puts the image it had back says so only after checking
/// that the container runs it.
#[test]
fn compose_replace_reports_the_image_it_put_back() {
    let example = ComposeExample::new();
    example.mark_stale_once();

    let ran = example.run(
        &["torii:0.2.0"],
        &[("READY_SECS", "1"), ("SETTLE_SECS", "0")],
    );

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    assert_eq!(example.image_of("torii-a"), "torii:0.1.0");
    let stdout = text(&ran.stdout);
    assert!(stdout.contains("a: ready on torii:0.1.0"), "{stdout}");
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("back on torii:0.1.0"), "{stderr}");
    assert!(!stderr.contains("was not restored"), "{stderr}");
}

#[test]
fn compose_replace_changes_nothing_while_another_runs() {
    let example = ComposeExample::new();
    let before = example.env_file();
    let lock = example.example.path().join(".replace.lock");
    fs::create_dir(&lock).unwrap();

    let ran = example.run(&["torii:0.2.0"], &[("SETTLE_SECS", "0")]);

    assert_eq!(ran.status.code(), Some(1), "{}", text(&ran.stderr));
    let stderr = text(&ran.stderr);
    assert!(stderr.contains("another replace.sh"), "{stderr}");
    assert_eq!(example.env_file(), before);
    assert!(lock.exists(), "the lock of the other was removed");

    fs::remove_dir(&lock).unwrap();
    let ran = example.run(&["torii:0.2.0"], &[("SETTLE_SECS", "0")]);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
    assert!(!lock.exists(), "its own lock was left");
}

#[test]
fn compose_replace_without_an_argument_exits_two_with_usage() {
    let replace = Path::new(env!("CARGO_MANIFEST_DIR")).join("deploy/compose/replace.sh");

    for args in [
        vec![],
        vec!["0.2.0", "extra"],
        vec![""],
        vec!["-x"],
        vec!["torii:1|e"],
        vec!["torii:1&"],
        vec!["torii:1\nTORII_B_IMAGE=x"],
        vec!["torii 1"],
        vec!["torii:\u{e9}"],
    ] {
        let ran = Command::new(&replace).args(&args).output().unwrap();
        assert_eq!(ran.status.code(), Some(2), "{}", text(&ran.stderr));
        let stderr = text(&ran.stderr);
        assert!(stderr.contains("usage: replace.sh <image>"), "{stderr}");
        assert!(ran.stdout.is_empty(), "{}", text(&ran.stdout));
    }
}
