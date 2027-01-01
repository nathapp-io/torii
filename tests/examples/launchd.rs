//! The launchd service, its daily backup, and the script that installs them.

use super::repository_file;

#[test]
fn the_systemd_backup_runs_daily_and_keeps_two_weeks() {
    let service = repository_file("deploy/systemd/torii-backup.service");
    let timer = repository_file("deploy/systemd/torii-backup.timer");

    let lines: Vec<&str> = service.lines().collect();
    for line in [
        "Type=oneshot",
        "User=torii",
        "UMask=0077",
        "Environment=TORII_HOME=/var/lib/torii",
        "StateDirectory=torii torii-backups",
        "StateDirectoryMode=0700",
        "ExecStart=/opt/torii/torii backup /var/lib/torii-backups --keep 14",
    ] {
        assert!(lines.contains(&line), "{line} is missing:\n{service}");
    }
    for line in [
        "OnCalendar=*-*-* 03:30:00",
        "Persistent=true",
        "WantedBy=timers.target",
    ] {
        assert!(timer.lines().any(|l| l == line), "{line}:\n{timer}");
    }
}

/// The script needs `plutil`, which only macOS has.
#[cfg(target_os = "macos")]
mod script {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use crate::{script, text};

    /// Stands in for `cargo build`: the binary it leaves knows `--version` and,
    /// unless the environment says otherwise, `backup`.
    const CARGO: &str = r#"#!/bin/sh
mkdir -p "$CARGO_TARGET_DIR/release"
cat > "$CARGO_TARGET_DIR/release/torii" <<'END'
#!/bin/sh
case "$1" in
    --version) echo "torii 0.0.0" ;;
    backup) [ -z "$TORII_IS_OLD" ] ;;
    alerts)
        [ -z "$TORII_IS_OLD" ] || exit 2
        [ "$3" = --help ] || [ -z "$CHECK_FAILS" ]
        ;;
    *) exit 2 ;;
esac
END
"#;

    /// Stands in for `launchctl`: a file for each service that is loaded. As
    /// launchd does, it refuses to load one twice.
    const LAUNCHCTL: &str = r#"#!/bin/sh
case "$1" in
    print) [ -e "$STANDINS/${2##*/}" ] ;;
    bootout) rm "$STANDINS/${2##*/}" ;;
    bootstrap)
        name=$(basename "$3" .plist)
        [ -e "$3" ] && [ ! -e "$STANDINS/$name" ] && : > "$STANDINS/$name"
        ;;
    *)
        echo "launchctl stand-in: unexpected arguments: $*" >&2
        exit 2
        ;;
esac
"#;

    const SERVICE: &str = "io.torii";
    const BACKUP: &str = "io.torii.backup";
    const CHECK: &str = "io.torii.check";

    /// The home directory of a user, with stand-ins on the `PATH`.
    struct Mac {
        user: TempDir,
        bin: TempDir,
        loaded: TempDir,
    }

    impl Mac {
        fn new() -> Mac {
            let mac = Mac {
                user: TempDir::new().unwrap(),
                bin: TempDir::new().unwrap(),
                loaded: TempDir::new().unwrap(),
            };
            script(&mac.bin.path().join("cargo"), CARGO);
            script(&mac.bin.path().join("launchctl"), LAUNCHCTL);
            mac
        }

        fn installed() -> Mac {
            let mac = Mac::new();
            mac.does(&[]);
            mac
        }

        fn command(&self, args: &[&str]) -> Command {
            let path = std::env::var("PATH").unwrap_or_default();
            let mut command = Command::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/deploy/install-service.sh"
            ));
            command
                .args(args)
                .env("PATH", format!("{}:{path}", self.bin.path().display()))
                .env("HOME", self.user.path())
                .env("STANDINS", self.loaded.path())
                .env("CARGO_TARGET_DIR", self.user.path().join("target"))
                .env_remove("TORII_HOME");
            command
        }

        /// Runs the script, which must succeed.
        fn does(&self, args: &[&str]) -> String {
            let done = self.command(args).output().unwrap();
            assert!(done.status.success(), "{}", text(&done.stderr));
            text(&done.stdout)
        }

        fn loaded(&self) -> Vec<String> {
            let names = fs::read_dir(self.loaded.path()).unwrap();
            let mut names: Vec<String> = names
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn torii(&self) -> PathBuf {
            self.user.path().join(".torii")
        }

        fn plist(&self, label: &str) -> PathBuf {
            let agents = self.user.path().join("Library/LaunchAgents");
            agents.join(format!("{label}.plist"))
        }

        fn job(&self, label: &str) -> Value {
            plist(&self.plist(label))
        }
    }

    fn plist(path: &Path) -> Value {
        let read = Command::new("plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(path)
            .output()
            .unwrap();
        assert!(read.status.success(), "{}", text(&read.stdout));
        serde_json::from_slice(&read.stdout).unwrap()
    }

    fn refusal(refused: Output) -> String {
        assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stdout));
        text(&refused.stderr)
    }

    #[test]
    fn the_service_writes_a_log_that_torii_rotates() {
        let mac = Mac::installed();

        let job = mac.job(SERVICE);
        let logs = mac.torii().join("logs");
        assert_eq!(
            job["EnvironmentVariables"],
            json!({"TORII_HOME": mac.torii(), "TORII_LOG_FILE": logs.join("torii.log")})
        );
        assert_eq!(
            job["ProgramArguments"],
            json!([mac.torii().join("bin/torii"), "serve"])
        );
        assert_eq!(mac.loaded(), [SERVICE], "no backup unless asked for");
    }

    #[test]
    fn a_daily_backup_goes_to_the_folder_named_last() {
        let mac = Mac::installed();

        mac.does(&["backup-daily", "/Volumes/other/first"]);
        mac.does(&["backup-daily", "/Volumes/a & b/torii backups"]);

        let job = mac.job(BACKUP);
        assert_eq!(
            job["ProgramArguments"],
            json!([
                mac.torii().join("bin/torii"),
                "backup",
                "/Volumes/a & b/torii backups",
                "--keep",
                "14"
            ])
        );
        assert_eq!(
            job["EnvironmentVariables"],
            json!({"TORII_HOME": mac.torii()})
        );
        assert_eq!(
            job["StartCalendarInterval"],
            json!({"Hour": 3, "Minute": 30})
        );
        let log = json!(mac.torii().join("logs/backup.log"));
        assert_eq!(job["StandardOutPath"], log);
        assert_eq!(job["StandardErrorPath"], log);
        assert_eq!(job["Label"], BACKUP);
        assert_eq!(mac.loaded(), [SERVICE, BACKUP]);
    }

    #[test]
    fn installing_again_keeps_the_daily_backup() {
        let mac = Mac::installed();
        mac.does(&["backup-daily", "/Volumes/other"]);
        let before = mac.job(BACKUP);

        mac.does(&[]);

        assert_eq!(mac.job(BACKUP), before);
        assert_eq!(mac.loaded(), [SERVICE, BACKUP]);
    }

    #[test]
    fn the_daily_backup_can_be_turned_off() {
        let mac = Mac::installed();
        mac.does(&["backup-daily", "/Volumes/other"]);

        mac.does(&["backup-off"]);
        mac.does(&["backup-off"]);

        assert_eq!(mac.loaded(), [SERVICE]);
        assert!(!mac.plist(BACKUP).exists());
        assert!(mac.plist(SERVICE).exists());
    }

    #[test]
    fn uninstall_removes_the_daily_backup_too() {
        let mac = Mac::installed();
        mac.does(&["backup-daily", "/Volumes/other"]);

        mac.does(&["uninstall"]);

        assert!(mac.loaded().is_empty());
        assert!(!mac.plist(BACKUP).exists());
        assert!(!mac.plist(SERVICE).exists());
        assert!(mac.torii().join("config.toml").exists());
    }

    #[test]
    fn a_check_runs_every_five_minutes_and_can_be_turned_off() {
        let mac = Mac::installed();
        let torii = mac.torii().join("bin/torii");

        mac.does(&["check-on"]);
        let alone = mac.job(CHECK);
        mac.does(&["check-on", "/Volumes/a & b/torii backups"]);

        assert_eq!(alone["ProgramArguments"], json!([torii, "alerts", "check"]));
        let job = mac.job(CHECK);
        let folder = "/Volumes/a & b/torii backups";
        let words = json!([torii, "alerts", "check", "--backups", folder]);
        assert_eq!(job["ProgramArguments"], words);
        let home = json!({"TORII_HOME": mac.torii()});
        assert_eq!(job["EnvironmentVariables"], home);
        assert_eq!(job["StartInterval"], 300);
        assert_eq!(job["StandardOutPath"], "/dev/null");
        let log = json!(mac.torii().join("logs/check.log"));
        assert_eq!(job["StandardErrorPath"], log);
        assert_eq!(job["Label"], CHECK);
        assert_eq!(mac.loaded(), [SERVICE, CHECK]);
        mac.does(&["check-off"]);
        mac.does(&["check-off"]);
        assert_eq!(mac.loaded(), [SERVICE]);
        assert!(!mac.plist(CHECK).exists());
        mac.does(&["check-on"]);
        mac.does(&["uninstall"]);
        assert!(mac.loaded().is_empty() && !mac.plist(CHECK).exists());
    }

    #[test]
    fn a_check_that_could_not_work_is_refused() {
        let mac = Mac::new();
        let run = |args: &[&str]| refusal(mac.command(args).output().unwrap());

        assert!(run(&["check-on"]).contains("not installed"));
        mac.does(&[]);
        assert!(run(&["check-on", "backups"]).contains("absolute path"));
        assert!(run(&["check-off", "/Volumes/other"]).contains("usage:"));
        for (variable, says) in [
            ("TORII_IS_OLD", "too old"),
            ("CHECK_FAILS", "not turned on"),
        ] {
            let mut command = mac.command(&["check-on"]);
            let said = refusal(command.env(variable, "yes").output().unwrap());
            assert!(said.contains(says), "{said}");
        }

        assert_eq!(mac.loaded(), [SERVICE]);
        assert!(!mac.plist(CHECK).exists());
    }

    #[test]
    fn a_daily_backup_that_could_not_work_is_refused() {
        let mac = Mac::new();
        let run = |args: &[&str]| refusal(mac.command(args).output().unwrap());

        assert!(run(&["backup-daily", "/Volumes/other"]).contains("not installed"));
        mac.does(&[]);
        assert!(run(&["backup-daily", "backups"]).contains("absolute path"));
        assert!(run(&["backup-daily", ""]).contains("absolute path"));
        assert!(run(&["backup-daily"]).contains("usage:"));
        assert!(run(&["backup-off", "/Volumes/other"]).contains("usage:"));
        let mut old = mac.command(&["backup-daily", "/Volumes/other"]);
        let old = refusal(old.env("TORII_IS_OLD", "yes").output().unwrap());
        assert!(old.contains("too old"), "{old}");

        assert_eq!(mac.loaded(), [SERVICE]);
        assert!(!mac.plist(BACKUP).exists());
    }
}
