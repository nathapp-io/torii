use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::{Fault, run};

const LONG: Duration = Duration::from_secs(20);

/// A shell with a line for it: a script made here could still be open for
/// writing in another test's child, and then it does not start.
fn shell(line: &str, dir: &Path) -> Vec<String> {
    let dir = dir.display().to_string();
    ["/bin/sh", "-c", line, "sh", &dir]
        .map(String::from)
        .to_vec()
}

#[tokio::test]
async fn the_command_gets_the_input_and_nothing_of_torii() {
    let dir = TempDir::new().unwrap();
    let command = shell(
        "cat > \"$1/in\"; env > \"$1/env\"; pwd > \"$1/pwd\"",
        dir.path(),
    );

    run(&command, b"{\"text\":\"hi\"}", LONG).await.unwrap();

    let read = |name| fs::read_to_string(dir.path().join(name)).unwrap();
    assert_eq!(read("in"), "{\"text\":\"hi\"}");
    assert_eq!(read("pwd"), "/\n");
    let names: Vec<String> = read("env")
        .lines()
        .filter_map(|line| line.split('=').next().map(String::from))
        // The shell's own.
        .filter(|name| !["PWD", "OLDPWD", "SHLVL", "_"].contains(&name.as_str()))
        .filter(|name| !name.starts_with("__CF"))
        .collect();
    for name in &names {
        assert!(["PATH", "HOME"].contains(&name.as_str()), "{names:?}");
    }
    assert!(names.contains(&"PATH".to_string()), "{names:?}");
}

#[tokio::test]
async fn one_that_does_not_read_its_input_is_no_failure() {
    let dir = TempDir::new().unwrap();
    let large = vec![b'x'; 1 << 20];

    run(&shell("exit 0", dir.path()), &large, LONG)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_failure_is_told_by_its_code() {
    let dir = TempDir::new().unwrap();

    let fault = run(&shell("exit 7", dir.path()), b"", LONG).await;
    assert!(matches!(fault, Err(Fault::Failed(Some(7)))), "{fault:?}");
    let fault = run(&shell("kill -9 $$", dir.path()), b"", LONG).await;
    assert!(matches!(fault, Err(Fault::Failed(None))), "{fault:?}");
}

/// Also what it started itself.
#[tokio::test]
async fn a_slow_one_is_ended_with_all_it_started() {
    let dir = TempDir::new().unwrap();
    let line = "(sleep 2; touch \"$1/late\") & sleep 60";
    let began = Instant::now();

    let fault = run(&shell(line, dir.path()), b"", Duration::from_millis(500)).await;

    assert!(matches!(fault, Err(Fault::Slow(_))), "{fault:?}");
    assert!(began.elapsed() < Duration::from_secs(10));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!dir.path().join("late").exists());
}

/// As when torii stops.
#[tokio::test]
async fn one_that_is_given_up_is_ended() {
    let dir = TempDir::new().unwrap();
    let command = shell("sleep 2; touch \"$1/late\"", dir.path());

    let given_up = tokio::time::timeout(Duration::from_millis(500), run(&command, b"", LONG));

    assert!(given_up.await.is_err());
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!dir.path().join("late").exists());
}

#[tokio::test]
async fn one_that_others_may_change_is_not_run() {
    let dir = TempDir::new().unwrap();
    let inner = dir.path().join("in");
    fs::create_dir(&inner).unwrap();
    let program = inner.join("tell");
    fs::write(&program, "#!/bin/sh\n").unwrap();
    let command = vec![program.display().to_string()];
    let mode = |path: &Path, mode| fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();

    for (file, folder) in [
        (0o722, 0o700),
        (0o777, 0o700),
        (0o700, 0o777),
        (0o700, 0o770),
    ] {
        mode(&program, file);
        mode(&inner, folder);
        let fault = run(&command, b"", LONG).await;
        assert!(
            matches!(fault, Err(Fault::Open)),
            "{file:o} {folder:o}: {fault:?}"
        );
    }
    // By a link that is safe itself.
    mode(&inner, 0o700);
    mode(&program, 0o777);
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&program, &link).unwrap();
    let fault = run(&[link.display().to_string()], b"", LONG).await;
    assert!(matches!(fault, Err(Fault::Open)), "{fault:?}");
}

/// Whoever may change the link in the middle decides what is run.
#[tokio::test]
async fn a_link_on_the_way_that_others_may_change_is_not_followed() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let open = dir.path().join("open");
    fs::create_dir(&open).unwrap();
    let mode = |mode| fs::set_permissions(&open, Permissions::from_mode(mode)).unwrap();
    symlink("/bin/sh", open.join("middle")).unwrap();
    symlink("/bin", open.join("folder")).unwrap();
    symlink("open/middle", dir.path().join("to-file")).unwrap();
    symlink("open/folder", dir.path().join("to-folder")).unwrap();
    symlink("loop", dir.path().join("loop")).unwrap();
    let words = |name: &str| {
        let program = dir.path().join(name).display().to_string();
        [program, "-c".to_string(), "exit 0".to_string()]
    };

    for name in ["to-file", "to-folder/sh"] {
        mode(0o700);
        run(&words(name), b"", LONG).await.unwrap();
        mode(0o777);
        let fault = run(&words(name), b"", LONG).await;
        assert!(matches!(fault, Err(Fault::Open)), "{name}: {fault:?}");
    }
    let fault = run(&words("loop"), b"", LONG).await;
    assert!(matches!(fault, Err(Fault::Missing(_))), "{fault:?}");
}

#[tokio::test]
async fn one_that_is_not_there_or_no_program_is_said_without_its_path() {
    let dir = TempDir::new().unwrap();
    let plain = dir.path().join("zz-plain");
    fs::write(&plain, "x").unwrap();
    fs::set_permissions(&plain, Permissions::from_mode(0o600)).unwrap();

    for path in [
        dir.path().join("zz-absent"),
        plain,
        dir.path().to_path_buf(),
    ] {
        let fault = run(&[path.display().to_string()], b"", LONG).await;

        let said = fault.unwrap_err().to_string();
        assert!(!said.contains("zz"), "{said}");
        assert!(!said.contains(dir.path().to_str().unwrap()), "{said}");
    }
}
