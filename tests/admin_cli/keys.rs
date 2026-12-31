//! `torii key`: what it prints, and the line each change leaves in the log.

use std::io::Write;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tracing::subscriber::NoSubscriber;

use super::support::*;

#[tokio::test]
async fn existing_commands_print_what_they_did() {
    let (_upstream, gateway) = setup().await;

    let created = ok(&gateway, &["key", "create", "a"]).await;
    assert_eq!(created.stderr, "shown once; store it now\n");
    assert!(created.stdout.starts_with("torii_") && created.stdout.lines().count() == 1);
    for args in [
        &["key", "disable", "1"][..],
        &["key", "enable", "1"],
        &["key", "limit", "1", "day:requests=9"],
    ] {
        let ran = ok(&gateway, args).await;
        assert_eq!(
            (ran.stdout.as_str(), ran.stderr.as_str()),
            ("", ""),
            "{args:?}"
        );
    }

    let list = ok(&gateway, &["key", "list"]).await.stdout;
    let header: Vec<_> = list.lines().next().unwrap().split_whitespace().collect();
    let expected = [
        "ID",
        "LABEL",
        "ENABLED",
        "PROVIDERS",
        "LIMITS",
        "PROJECT",
        "UNCOUNTED",
        "PARALLEL",
        "EXPIRES",
        "LAST_USED",
    ];
    assert_eq!(header, expected);
    let a = [
        "1",
        "a",
        "yes",
        "all",
        "day:requests=9",
        "default",
        "allow",
        "-",
        "-",
        "-",
    ];
    assert_eq!(row(&list, "a"), a);
    let (_, listed) = admin(&gateway, "GET", "/keys", "").await;
    let listed: Value = serde_json::from_str(&listed).unwrap();
    let expected = json!([{
        "id": 1, "label": "a", "providers": null, "enabled": true,
        "limits": ["day:requests=9"], "project": "default",
        "uncounted": "allow", "stopped_until": null, "parallel": null,
        "created_at": "2027-01-15T08:00:00Z", "expires_at": null, "expired": false, "last_used": null,
    }]);
    assert_eq!(listed, expected);
}

#[tokio::test]
async fn replace_prints_only_the_key_to_stdout() {
    let (_upstream, gateway) = setup().await;
    gateway.account("prov", "one", "sk-marker").await;
    let first = ok(&gateway, &["key", "create", "a"]).await.stdout;

    let replaced = ok(&gateway, &["key", "replace", "1"]).await;

    let said = "shown once; store it now\nthe old key no longer works\n";
    assert_eq!(replaced.stderr, said);
    let second = replaced.stdout.strip_suffix('\n').unwrap();
    assert!(second.starts_with("torii_") && !second.contains(char::is_whitespace));
    assert_eq!(proxy(&gateway, first.trim_end(), "prov").await, 401);
    assert_eq!(proxy(&gateway, second, "prov").await, 200);
    let (_, listed) = admin(&gateway, "GET", "/keys", "").await;
    assert!(!listed.contains("torii_"), "{listed}");
}

#[tokio::test]
async fn edit_without_a_change_is_refused() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a"]).await;

    for args in [
        &["key", "edit", "1"][..],
        &["project", "edit", "default"],
        &["key", "edit", "1", "--providers", "prov", "--all-providers"],
        &[
            "project",
            "edit",
            "default",
            "--providers",
            "prov",
            "--all-providers",
        ],
    ] {
        let ran = run_in(gateway.home.path(), args, b"").await;

        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.stderr);
    }
}

#[tokio::test]
async fn a_key_pasted_into_a_key_command_is_not_repeated() {
    let (_upstream, gateway) = setup().await;
    let pasted = "torii_zz-pasted";

    for args in [
        &["key", "delete", pasted][..],
        &["key", "replace", pasted],
        &["key", "edit", pasted, "--label", "a"],
        &["key", "limit", pasted],
        &["key", "uncounted", pasted, "refuse"],
        &["key", "uncounted", "1", pasted],
        &["key", "enable", pasted],
        &["key", "disable", pasted],
        &["key", "delete", "1", pasted],
        &["key", "list", pasted],
        &["key", pasted],
        &["help", "key", "delete", pasted],
    ] {
        let ran = run_in(gateway.home.path(), args, b"").await;

        assert_eq!(ran.code, Some(2), "{args:?}");
        let said = ran.stdout + &ran.stderr;
        assert!(!said.contains("zz-pasted"), "{args:?}: {said}");
        assert!(said.contains("usage: torii key"), "{args:?}: {said}");
    }
    // Help is still given.
    let help = ok(&gateway, &["key", "delete", "--help"]).await;
    assert!(help.stdout.contains("Delete a key"), "{}", help.stdout);
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[tokio::test]
async fn each_change_is_logged_once() {
    // Only this thread is captured; the gateway runs on it.
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // test's thread could be cached as disabled; a second one prevents that.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let (_upstream, gateway) = setup().await;
    let changes = || -> Vec<String> {
        let text = captured.text();
        let lines = text.lines().filter(|line| line.contains("by="));
        lines.map(String::from).collect()
    };

    let steps = [
        ("project create zz-app", "project created project_id=2"),
        (
            "project edit zz-app --name zz-web",
            "project changed project_id=2",
        ),
        (
            "project limit zz-web day:requests=9",
            "project limits set project_id=2",
        ),
        ("project disable zz-web", "project disabled project_id=2"),
        ("project enable zz-web", "project enabled project_id=2"),
        (
            "key create zz-label --project zz-web",
            "key created key_id=1",
        ),
        ("key edit 1 --label zz-new", "key changed key_id=1"),
        ("key replace 1", "key replaced key_id=1"),
        ("key disable 1", "key disabled key_id=1"),
        ("key enable 1", "key enabled key_id=1"),
        ("key limit 1 day:requests=9", "key limits set key_id=1"),
        ("key delete 1", "key deleted key_id=1"),
        ("project delete zz-web", "project deleted project_id=2"),
        ("account add prov zz-account", "account added account_id=1"),
        ("account disable 1", "account disabled account_id=1"),
        ("account enable 1", "account enabled account_id=1"),
        (
            "account order prov zz-account",
            "account order set provider=\"prov\"",
        ),
    ];
    for (count, (command, said)) in steps.into_iter().enumerate() {
        let args: Vec<&str> = command.split_whitespace().collect();
        let ran = run_in(gateway.home.path(), &args, b"sk-marker\n").await;
        assert_eq!(ran.code, Some(0), "{command}: {}", ran.stderr);

        let lines = changes();
        assert_eq!(lines.len(), count + 1, "{command}: {lines:#?}");
        let line = &lines[count];
        assert!(line.contains(" INFO "), "{line}");
        assert!(line.ends_with(&format!(": {said} by=\"cli\"")), "{line}");
    }
    // A change that is refused is none.
    for command in [
        "key delete 1",
        "project delete default",
        "account disable 9",
    ] {
        let args: Vec<&str> = command.split_whitespace().collect();
        let ran = run_in(gateway.home.path(), &args, b"").await;
        assert_eq!(ran.code, Some(1), "{command}");
    }
    // Nor is one that changes nothing.
    ok(&gateway, &["key", "create", "zz-other"]).await;
    let nothing = [
        json!({}),
        json!({"providers": null}),
        json!({"all_providers": false}),
    ];
    for target in ["/keys/2", "/projects/default"] {
        for body in &nothing {
            let (status, reply) = admin(&gateway, "PATCH", target, &body.to_string()).await;
            assert_eq!(status, 400, "{target} {body}: {reply}");
            assert_eq!(reply, r#"{"error":"nothing to change"}"#, "{target} {body}");
        }
    }
    // The one more is the key made just above.
    assert_eq!(changes().len(), steps.len() + 1, "{:#?}", changes());

    let log = captured.text();
    for absent in ["zz-", "sk-marker", "torii_"] {
        assert!(!log.contains(absent), "{absent} in:\n{log}");
    }
}
