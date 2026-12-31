//! `torii alerts test`.

use serde_json::Value;

use super::common::TestGateway;
use super::support::*;

async fn with(line: &str, dir: &std::path::Path) -> TestGateway {
    let words = ["/bin/sh", "-c", line, dir.to_str().unwrap()];
    let command = serde_json::to_string(&words).unwrap();
    TestGateway::start(&format!("[alerts]\ncommand = {command}\n")).await
}

#[tokio::test]
async fn a_test_alert_reaches_the_command() {
    let dir = tempfile::TempDir::new().unwrap();
    let gateway = with("cat > \"$0/told\"", dir.path()).await;

    let ran = ok(&gateway, &["alerts", "test"]).await;

    assert!(ran.stdout.contains("the command ran"), "{}", ran.stdout);
    let told = std::fs::read(dir.path().join("told")).unwrap();
    let told: Value = serde_json::from_slice(&told).unwrap();
    assert_eq!(told["event"], "test");
    assert_eq!(told["time"], "2027-01-15T08:00:00Z");
    assert!(told.get("provider").is_none(), "{told}");
}

#[tokio::test]
async fn a_command_that_fails_or_is_not_set_is_said() {
    let dir = tempfile::TempDir::new().unwrap();
    let fails = with("echo zz-secret; exit 3", dir.path()).await;
    let none = TestGateway::start("").await;

    for (gateway, says) in [(&fails, "exit code 3"), (&none, "[alerts]")] {
        let ran = run_in(gateway.home.path(), &["alerts", "test"], b"").await;

        assert_eq!(ran.code, Some(1));
        assert!(ran.stderr.contains(says), "{}", ran.stderr);
        assert!(!ran.stderr.contains("zz-secret"), "{}", ran.stderr);
        assert!(!ran.stderr.contains("/bin/sh"), "{}", ran.stderr);
    }
}
