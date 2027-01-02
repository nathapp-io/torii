//! `torii config check`, through the built binary.

use super::support::*;

const GOOD: &str = "the config is good\n";
const ALONE: &str =
    "no running torii answered, so the file was not compared with its accounts and requests\n";
/// Nothing to warn of.
const CLOSED: &str =
    "[providers.prov]\nbase_url = \"https://example.test\"\nallow_paths = [\"inference\"]\n";

async fn check_alone(config: &str) -> Ran {
    let home = tempfile::TempDir::new().unwrap();
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let ran = run_in(home.path(), &["config", "check"], b"").await;
    let left: Vec<_> = std::fs::read_dir(home.path()).unwrap().collect();
    assert_eq!(left.len(), 1, "it made a file");
    ran
}

#[tokio::test]
async fn a_good_file_is_good_without_a_gateway() {
    let ran = check_alone(CLOSED).await;

    assert_eq!((ran.code, ran.stdout.as_str()), (Some(0), GOOD));
    assert_eq!(ran.stderr, ALONE);
}

#[tokio::test]
async fn a_bad_file_fails_and_says_where_without_a_value() {
    for (config, says) in [
        ("listen = \"zz-value\"\n", "`listen`"),
        ("[alerts]\n\nlimit_percent = \"zz-value\"\n", "line 3"),
        (
            "[providers.prov]\nbase_url = \"ftp://zz-value\"\n",
            "provider `prov`: `base_url`",
        ),
        (
            "[providers.prov]\nbase_url = \"https://a.test\"\nno_such = 1\n",
            "no_such",
        ),
    ] {
        let ran = check_alone(config).await;

        assert_eq!((ran.code, ran.stdout.as_str()), (Some(1), ""), "{config}");
        assert!(ran.stderr.starts_with("torii: "), "{}", ran.stderr);
        assert!(ran.stderr.contains(says), "{}", ran.stderr);
        assert!(!ran.stderr.contains("zz-value"), "{}", ran.stderr);
    }
    let home = tempfile::TempDir::new().unwrap();
    let missing = run_in(home.path(), &["config", "check"], b"").await;
    assert_eq!(missing.code, Some(1));
}

#[tokio::test]
async fn another_file_is_checked_and_the_one_in_use_is_left_alone() {
    let (_upstream, gateway) = setup().await;
    let in_use = gateway.home.path().join("config.toml");
    let before = std::fs::read(&in_use).unwrap();
    let other = gateway.home.path().join("other.toml");

    std::fs::write(&other, "listen = 1\n").unwrap();
    let args = ["config", "check", other.to_str().unwrap()];
    let bad = run_in(gateway.home.path(), &args, b"").await;
    std::fs::write(&other, CLOSED).unwrap();
    let good = ok(&gateway, &args).await;

    assert_eq!(bad.code, Some(1));
    assert_eq!((good.stdout.as_str(), good.stderr.as_str()), (GOOD, ""));
    assert_eq!(std::fs::read(&in_use).unwrap(), before);
    let reload = ok(&gateway, &["reload"]).await;
    assert_eq!(reload.stdout, "nothing changed\n");
}

#[tokio::test]
async fn what_the_gateway_has_and_the_file_lacks_is_warned_of() {
    let (upstream, gateway) = setup().await;
    let key = gateway.key("caller").await;
    gateway.account("prov", "one", "sk-marker").await;
    gateway.account("other", "one", "sk-marker").await;
    let used = |model: &str| WITH_USAGE.replace("claude-x", model);
    // One with a price, one without, twice, and one of a provider without any.
    for (provider, model) in [
        ("prov", "claude-x"),
        ("prov", "claude-y"),
        ("prov", "claude-y"),
        ("other", "claude-z"),
    ] {
        answer(&upstream, 200, &used(model));
        assert_eq!(proxy(&gateway, &key, provider).await, 200);
    }
    assert!(
        gateway
            .store
            .flush(std::time::Duration::from_secs(10))
            .await
    );

    let ran = ok(&gateway, &["config", "check"]).await;

    assert_eq!(ran.stdout, GOOD);
    let warnings: Vec<_> = ran.stderr.lines().collect();
    assert_eq!(warnings.len(), 2, "{}", ran.stderr);
    assert!(warnings[0].contains("reach every path of other, prov"));
    let price = "warning: prov has no price for claude-y, which was used in the last 7 days";
    assert_eq!(warnings[1], price);

    let file = gateway.home.path().join("next.toml");
    std::fs::write(&file, CLOSED).unwrap();
    let ran = ok(&gateway, &["config", "check", file.to_str().unwrap()]).await;
    let missing = "warning: there are accounts for other, which the config does not have\n";
    assert_eq!(ran.stderr, missing);
}

#[tokio::test]
async fn an_alerts_program_that_cannot_run_is_warned_of_and_never_run() {
    let dir = tempfile::TempDir::new().unwrap();
    let program = dir.path().join("zz-program");
    let config = format!("[alerts]\ncommand = [\"{}\"]\n{CLOSED}", program.display());
    let warning = "warning: the program of `alerts.command` is not there or cannot be run, so no \
                   alert would be told\n";

    let missing = check_alone(&config).await;
    std::fs::write(
        &program,
        format!("#!/bin/sh\ntouch {}/ran\n", dir.path().display()),
    )
    .unwrap();
    let not_allowed = check_alone(&config).await;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runs = check_alone(&config).await;

    for ran in [missing, not_allowed] {
        assert_eq!(ran.code, Some(0), "torii starts all the same");
        assert_eq!(ran.stderr, format!("{ALONE}{warning}"));
    }
    assert_eq!(runs.stderr, ALONE);
    assert!(!dir.path().join("ran").exists());
}
