use std::path::Path;
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use tempfile::TempDir;
use tokio::sync::oneshot;

use super::*;

const BEFORE: &str = r#"
[providers.a]
base_url = "https://a.test"
[providers.b]
base_url = "https://b.test"
[providers.d]
base_url = "https://d.test"
"#;

/// A live config over a file that holds `text`.
fn live(text: &str) -> (TempDir, PathBuf, Live) {
    let home = TempDir::new().unwrap();
    let path = home.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    let live = Live::new(Config::parse(text).unwrap(), path.clone());
    (home, path, live)
}

/// A reload as far as the config goes.
async fn reload(live: &Live) -> Result<Changes, ReloadError> {
    Ok(live.begin().await?.commit())
}

#[tokio::test]
async fn changes_name_ids_and_settings_only() {
    let (_home, path, live) = live(BEFORE);
    let after = r#"
[providers.b]
base_url = "https://zz-new-host.test"
allow_paths = ["v1/zz-path"]
[providers.b.prices]
zz-model = { input = 7.25, output = 1.0 }
[providers.c]
base_url = "https://zz-third-host.test"
[providers.d]
base_url = "https://d.test"
"#;
    std::fs::write(path, after).unwrap();

    let changes = reload(&live).await.unwrap();

    let expected = Changes {
        added: vec!["c".to_string()],
        changed: vec![ChangedProvider {
            id: "b".to_string(),
            settings: ["base_url", "prices", "allow_paths"]
                .map(String::from)
                .to_vec(),
        }],
        removed: vec!["a".to_string()],
        settings: vec![],
        ui: None,
        warnings: vec![],
    };
    assert_eq!(changes, expected);
    let sent = serde_json::to_string(&changes).unwrap();
    for value in [
        "zz-new-host",
        "zz-third-host",
        "zz-model",
        "7.25",
        "zz-path",
    ] {
        assert!(!sent.contains(value), "{sent}");
    }
    let current = live.current();
    let ids: Vec<&String> = current.providers.keys().collect();
    assert_eq!(ids, ["b", "c", "d", "openai-codex"]);
}

#[test]
fn every_setting_is_compared_and_listed_in_order() {
    let old = Config::parse("[providers.p]\nbase_url = \"https://a.test\"").unwrap();
    let new = Config::parse(
        "[providers.p]\nbase_url = \"https://b.test\"\nwire = \"opaque\"\n\
             auth = \"bearer\"\nidle_timeout_secs = 5\nuser_agent = \"x/1\"\n\
             test_path = \"v1/models\"\ndisable_revoked = true\n\
             quota_path = \"usage\"\nprefer = \"emptiest\"\n\
             [providers.p.prices]\nm = { input = 1.0, output = 1.0 }",
    )
    .unwrap();

    let settings = changes(&old, &new).changed.remove(0).settings;

    let expected = [
        "base_url",
        "wire",
        "auth",
        "idle_timeout_secs",
        "user_agent",
        "prices",
        "test_path",
        "disable_revoked",
        "quota_path",
        "prefer",
    ];
    assert_eq!(settings, expected);
}

#[test]
fn a_change_within_a_price_tier_is_seen() {
    let with = |above: u32, input: f64| {
        let text = format!(
            "[providers.p]\nbase_url = \"https://a.test\"\n[providers.p.prices.m]\n\
             input = 1.0\noutput = 1.0\n\
             tiers = [{{ above_tokens = {above}, input = {input:.1}, output = 2.0 }}]"
        );
        Config::parse(&text).unwrap()
    };
    assert!(changes(&with(5, 2.0), &with(5, 2.0)).changed.is_empty());
    for new in [with(6, 2.0), with(5, 3.0)] {
        let settings = changes(&with(5, 2.0), &new).changed.remove(0).settings;
        assert_eq!(settings, ["prices"]);
    }
}

/// The settings that belong to no provider, in the order they are listed.
#[test]
fn a_setting_of_no_provider_is_listed_by_its_name() {
    let old = Config::parse("").unwrap();
    let new = Config::parse("trusted_proxies = [\"192.0.2.10\"]\n[stop]\nwait_secs = 5").unwrap();

    assert_eq!(changes(&old, &new).settings, ["stop", "trusted_proxies"]);
    assert!(changes(&old, &old).settings.is_empty());
    assert_eq!(changes(&new, &old).settings, ["stop", "trusted_proxies"]);
}

/// No provider changed, and yet the file's is in use.
#[tokio::test]
async fn a_change_of_a_setting_alone_is_taken() {
    let (_home, path, live) = live(BEFORE);
    std::fs::write(path, format!("{BEFORE}[stop]\nfinish_secs = 30")).unwrap();

    let pending = live.begin().await.unwrap();
    let wanted = pending.config().stop.finish;
    assert_eq!(wanted, Duration::from_secs(30));
    let before = live.current().stop.finish;
    let changes = pending.commit();

    assert_eq!(changes.settings, ["stop"]);
    assert_eq!(before, Duration::from_secs(3), "in use before the commit");
    assert_eq!(live.current().stop.finish, wanted);
}

#[tokio::test]
async fn the_same_file_changes_nothing() {
    let (_home, _path, live) = live(BEFORE);
    let before = live.current();

    let changes = reload(&live).await.unwrap();

    assert_eq!(changes, Changes::default());
    assert!(Arc::ptr_eq(&before, &live.current()));
}

#[tokio::test]
async fn an_unusable_file_keeps_the_old_config() {
    let (_home, path, live) = live(BEFORE);
    let before = live.current();
    let unusable = [
        Some("[providers.a\n"),
        Some("[providers.a]\nbase_url = \"ftp://a.test\""),
        None,
    ];

    for text in unusable {
        match text {
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }

        let refused = reload(&live).await;

        assert!(matches!(refused, Err(ReloadError::Config(_))), "{text:?}");
        assert!(Arc::ptr_eq(&before, &live.current()), "{text:?}");
    }
}

#[tokio::test]
async fn a_changed_listen_is_refused_whole() {
    let (_home, path, live) = live(BEFORE);
    let before = live.current();
    let after =
        format!("listen = \"127.0.0.1:9\"\n{BEFORE}[providers.c]\nbase_url = \"https://c.test\"");
    std::fs::write(path, after).unwrap();

    let refused = reload(&live).await;

    assert!(matches!(refused, Err(ReloadError::Listen("listen"))));
    assert_eq!(
        refused.unwrap_err().to_string(),
        "`listen` was changed, which needs a restart; nothing was applied"
    );
    assert!(Arc::ptr_eq(&before, &live.current()));
}

#[tokio::test]
async fn listen_is_compared_as_configured() {
    let any_port = "listen = \"127.0.0.1:0\"";
    for (before, after) in [(any_port, any_port), ("", "listen = \"127.0.0.1:8060\"")] {
        let (_home, path, live) = live(before);
        std::fs::write(path, after).unwrap();

        assert_eq!(reload(&live).await.unwrap(), Changes::default(), "{after}");
    }
}

fn one_provider(host: usize) -> String {
    format!("[providers.p]\nbase_url = \"https://h{host}.test\"")
}

/// Whether the config in use is what the file says.
fn follows(live: &Live, path: &Path) -> bool {
    changes(&live.current(), &Config::load(path).unwrap()) == Changes::default()
}

/// Replaced whole, so that no reload reads half a file.
fn replace(path: &Path, text: &str) {
    let written = path.with_extension("new");
    std::fs::write(&written, text).unwrap();
    std::fs::rename(written, path).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reloads_run_one_after_the_other() {
    let (_home, path, live) = live(&one_provider(0));
    let live = Arc::new(live);
    let reload = || {
        let live = live.clone();
        tokio::spawn(async move { reload(&live).await.map(drop) })
    };

    let mut reloads = Vec::new();
    for host in 1..=20 {
        replace(&path, &one_provider(host));
        reloads.push(reload());
    }
    for done in reloads {
        done.await.unwrap().unwrap();
    }
    assert!(follows(&live, &path));
}

/// A read that waits until it is let go, and says when it began. Those after
/// it read the file as usual.
fn held_first_read(live: &mut Live) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
    let (began, begun) = oneshot::channel();
    let (go, gone) = mpsc::channel::<()>();
    let held = Mutex::new(Some((began, gone)));
    live.load = Arc::new(move |path: &Path| {
        let read = Config::load(path);
        let first = held.lock().unwrap().take();
        if let Some((began, gone)) = first {
            began.send(()).unwrap();
            // Ends also when the test drops its end.
            let _ = gone.recv();
        }
        read
    });
    (begun, go)
}

/// A reading that takes long must not overtake a later one.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_reading_is_not_overtaken() {
    let (_home, path, mut live) = live(&one_provider(0));
    let (begun, go) = held_first_read(&mut live);
    let live = Arc::new(live);
    let reload = || {
        let live = live.clone();
        tokio::spawn(async move { reload(&live).await.map(drop) })
    };
    replace(&path, &one_provider(21));
    let slow = reload();
    begun.await.unwrap();
    replace(&path, &one_provider(22));
    let mut later = reload();
    // Time for the later one to finish, which it must not.
    let early = tokio::time::timeout(Duration::from_millis(200), &mut later).await;

    go.send(()).unwrap();

    slow.await.unwrap().unwrap();
    if early.is_err() {
        later.await.unwrap().unwrap();
    }
    assert!(follows(&live, &path));
}

#[tokio::test]
async fn a_read_that_never_returns_is_given_up() {
    let (_home, path, mut live) = live(&one_provider(0));
    let (begun, _go) = held_first_read(&mut live);
    let live = Arc::new(live);
    let stuck = tokio::spawn({
        let live = live.clone();
        async move { reload(&live).await }
    });
    begun.await.unwrap();

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6)).await;
    let refused = stuck.await.unwrap().unwrap_err();
    tokio::time::resume();

    let expected = format!(
        "reading config file {} took more than 5 seconds",
        path.display()
    );
    assert_eq!(refused.to_string(), expected);
    replace(&path, &one_provider(1));
    assert_eq!(reload(&live).await.unwrap().changed.len(), 1);
}

/// No provider changed, so nothing is listed, and yet the file's is in use.
#[tokio::test]
async fn a_change_of_the_ui_alone_is_taken() {
    let (_home, path, live) = live(BEFORE);
    std::fs::write(path, format!("{BEFORE}[ui]\nenabled = true")).unwrap();

    let pending = live.begin().await.unwrap();
    assert!(pending.config().ui.enabled);
    assert!(!live.current().ui.enabled, "in use before the commit");
    let changes = pending.commit();

    assert_eq!(changes, Changes::default());
    assert!(live.current().ui.enabled);
}

#[test]
fn an_older_answer_still_reads() {
    let older = r#"{"added":[],"changed":[],"removed":[]}"#;

    let changes: Changes = serde_json::from_str(older).unwrap();

    assert_eq!(changes, Changes::default());
}
