//! `torii reload`, through the built binary.

use super::common::{FakeUpstream, TestGateway};
use super::support::*;

/// Writes `config` where the gateway reads it from.
fn rewrite(gateway: &TestGateway, config: &str) {
    std::fs::write(gateway.home.path().join("config.toml"), config).unwrap();
}

/// A provider's table at `upstream`, with further lines of its own.
fn provider(id: &str, upstream: &FakeUpstream, more: &str) -> String {
    let address = upstream.addr;
    format!("[providers.{id}]\nbase_url = \"http://{address}\"\n{more}")
}

#[tokio::test]
async fn the_command_lists_what_changed() {
    let (upstream, gateway) = setup().await;
    let both = provider("prov", &upstream, "") + &provider("other", &upstream, "");
    rewrite(&gateway, &(both + &provider("gone", &upstream, "")));
    ok(&gateway, &["reload"]).await;
    let moved = format!(
        "[providers.prov]\nbase_url = \"http://{}/v2\"\n\
         [providers.prov.prices]\nclaude-x = {{ input = 1.0, output = 1.0 }}\n",
        upstream.addr
    );
    let after = moved
        + &provider("other", &upstream, "user_agent = \"example-tool/1.0\"\n")
        + &provider("new-one", &upstream, "")
        + &provider("new-two", &upstream, "");
    rewrite(&gateway, &after);

    let first = ok(&gateway, &["reload"]).await;
    let second = ok(&gateway, &["reload"]).await;

    assert_eq!(
        first.stdout,
        "added: new-one, new-two\n\
         changed: other (user_agent)\n\
         changed: prov (base_url, prices)\n\
         removed: gone\n"
    );
    assert_eq!(second.stdout, "nothing changed\n");
    let open = |ids: &str| {
        format!(
            "warning: gateway keys reach every path of {ids}, not only those that run a \
             model; set `allow_paths` in the config\n"
        )
    };
    let every = open("new-one, new-two, other, prov");
    assert_eq!(first.stderr, every);
    // Said again as long as it is so.
    assert_eq!(second.stderr, every);
}

/// The settings that belong to no provider are listed by name.
#[tokio::test]
async fn the_command_lists_the_settings_that_changed() {
    let (upstream, gateway) = setup().await;
    let before = provider("prov", &upstream, "allow_paths = [\"inference\"]\n");
    rewrite(&gateway, &before);
    ok(&gateway, &["reload"]).await;
    let after = format!(
        "trusted_proxies = [\"192.0.2.10\"]\n\
         [stop]\nwait_secs = 2\nfinish_secs = 30\n{before}"
    );
    rewrite(&gateway, &after);

    let ran = ok(&gateway, &["reload"]).await;

    assert_eq!(ran.stdout, "settings: stop, trusted_proxies\n");
    assert_eq!(ran.stderr, "");
}

#[tokio::test]
async fn a_refused_reload_says_so() {
    let (upstream, gateway) = setup().await;
    let listen = format!(
        "listen = \"127.0.0.1:9\"\n{}",
        provider("prov", &upstream, "")
    );
    let refused = [
        (
            "[providers.prov]\nbase_url = \"ftp://zz-value\"\n".to_string(),
            "invalid config: provider `prov`: `base_url` must use http or https",
        ),
        (
            listen,
            "`listen` was changed, which needs a restart; nothing was applied",
        ),
    ];

    for (config, message) in refused {
        rewrite(&gateway, &config);

        let ran = run_in(gateway.home.path(), &["reload"], b"").await;

        assert_eq!(ran.code, Some(1), "{message}");
        assert_eq!(ran.stdout, "", "{message}");
        let expected = format!("torii: {message}\nthe config in use is unchanged\n");
        assert_eq!(ran.stderr, expected);
    }
}

#[tokio::test]
async fn without_a_gateway_it_says_that() {
    let tmp = tempfile::TempDir::new().unwrap();
    let socket = tmp.path().join("admin.sock");

    let absent = run_in(tmp.path(), &["reload"], b"").await;
    // No socket at all to connect to, so no answer either.
    std::fs::write(&socket, "").unwrap();
    let silent = run_in(tmp.path(), &["reload"], b"").await;

    let path = socket.display();
    let expected = format!("torii: gateway is not running (no socket at {path})\n");
    assert_eq!((absent.code, absent.stderr), (Some(1), expected));
    // Whether it was applied is not known, so nothing is said of that.
    let expected = format!("torii: gateway is not answering on the socket at {path}: ");
    assert_eq!(silent.code, Some(1));
    assert!(silent.stderr.starts_with(&expected), "{}", silent.stderr);
    assert_eq!(silent.stderr.lines().count(), 1, "{}", silent.stderr);
}
