//! The CLI, driving the built binary against a running gateway.

#[path = "admin_cli/account_test.rs"]
mod account_test;
#[path = "admin_cli/alerts.rs"]
mod alerts;
#[path = "admin_cli/api.rs"]
mod api;
#[path = "admin_cli/ask.rs"]
mod ask;
mod common;
#[path = "admin_cli/config.rs"]
mod config;
#[path = "admin_cli/delete.rs"]
mod delete;
#[path = "admin_cli/expiry.rs"]
mod expiry;
#[path = "admin_cli/health.rs"]
mod health;
#[path = "admin_cli/json.rs"]
mod json;
#[path = "admin_cli/kept.rs"]
mod kept;
#[path = "admin_cli/keys.rs"]
mod keys;
#[path = "admin_cli/parallel.rs"]
mod parallel;
#[path = "admin_cli/projects.rs"]
mod projects;
#[path = "admin_cli/refused.rs"]
mod refused;
#[path = "admin_cli/reload.rs"]
mod reload;
#[path = "admin_cli/replace.rs"]
mod replace;
#[path = "admin_cli/requests.rs"]
mod requests;
#[path = "admin_cli/socket.rs"]
mod socket;
#[path = "admin_cli/support.rs"]
mod support;
#[path = "admin_cli/uncounted.rs"]
mod uncounted;
#[path = "admin_cli/usage.rs"]
mod usage;

use std::time::Duration;

use support::*;

#[tokio::test]
async fn key_create_prints_once_and_list_never_shows_it() {
    let (_upstream, gateway) = setup().await;

    let empty = ok(&gateway, &["key", "list"]).await;
    let created = ok(&gateway, &["key", "create", "nax", "--providers", "prov"]).await;
    let list = ok(&gateway, &["key", "list"]).await;

    assert_eq!(empty.stdout, "there are no keys\n");
    let key = created.stdout.strip_suffix('\n').unwrap();
    assert!(key.starts_with("torii_") && !key.contains(char::is_whitespace));
    assert!(created.stderr.contains("shown once; store it now"));
    assert!(list.stdout.starts_with("ID"), "{}", list.stdout);
    assert_eq!(row(&list.stdout, "nax")[..4], ["1", "nax", "yes", "prov"]);
    assert!(!list.stdout.contains("torii_"), "{}", list.stdout);
    assert_eq!(
        gateway
            .store
            .find_key(key)
            .await
            .unwrap()
            .unwrap()
            .key
            .label,
        "nax"
    );

    ok(&gateway, &["key", "disable", "1"]).await;
    assert_eq!(proxy(&gateway, key, "prov").await, 401);
    let list = ok(&gateway, &["key", "list"]).await;
    assert_eq!(row(&list.stdout, "nax")[2], "no");
    ok(&gateway, &["key", "enable", "1"]).await;
    assert!(
        gateway
            .store
            .find_key(key)
            .await
            .unwrap()
            .unwrap()
            .key
            .enabled
    );

    let missing = run_in(gateway.home.path(), &["key", "enable", "99"], b"").await;
    assert_eq!(missing.code, Some(1));
    assert!(missing.stderr.contains("no such key"), "{}", missing.stderr);
}

#[tokio::test]
async fn account_add_reads_secret_from_stdin_and_proxying_uses_it() {
    let (upstream, gateway) = setup().await;
    let empty = ok(&gateway, &["account", "list"]).await;
    let key = gateway.key("caller").await;

    let args = ["account", "add", "prov", "one"];
    let added = run_in(gateway.home.path(), &args, b"sk-cli\r\n").await;

    assert_eq!(empty.stdout, "there are no accounts\n");
    assert_eq!(added.code, Some(0), "{}", added.stderr);
    assert_eq!(proxy(&gateway, &key, "prov").await, 200);
    assert_eq!(secrets(&upstream), ["sk-cli"]);
    let list = ok(&gateway, &["account", "list"]).await;
    assert_eq!(
        row(&list.stdout, "one")[..4],
        ["1", "prov", "one", "active"]
    );
    for text in [&added.stdout, &added.stderr, &list.stdout] {
        assert!(!text.contains("sk-cli"), "{text}");
    }
}

#[tokio::test]
async fn account_add_rejects_unknown_provider_and_empty_secret() {
    let (_upstream, gateway) = setup().await;
    let home = gateway.home.path();
    let cases: [(&str, &[u8], &str); 6] = [
        ("nope", b"sk-marker\n", "provider"),
        ("prov", b"\n", "empty"),
        ("prov", b"", "empty"),
        ("prov", b"sk-\x01marker\n", "header"),
        ("prov", b" sk-marker\n", "header"),
        ("prov", b"sk-\xffmarker\n", "header"),
    ];

    for (provider, stdin, expected) in cases {
        let ran = run_in(home, &["account", "add", provider, "one"], stdin).await;

        assert_eq!(ran.code, Some(1), "{stdin:?}");
        assert!(ran.stderr.contains(expected), "{}", ran.stderr);
        assert!(!ran.stderr.contains("marker"), "{}", ran.stderr);
    }
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_secret_given_as_an_argument_is_refused_and_not_echoed() {
    let (_upstream, gateway) = setup().await;
    for extra in [
        &["sk-marker"][..],
        &["--secret=sk-marker"],
        &["--secret", "sk-marker"],
        &["-sk-marker"],
    ] {
        let args = [&["account", "add", "prov", "one"][..], extra].concat();

        let ran = run_in(gateway.home.path(), &args, b"").await;

        assert_eq!(ran.code, Some(2), "{extra:?}");
        assert!(ran.stderr.contains("stdin"), "{}", ran.stderr);
        assert!(!ran.stderr.contains("marker"), "{}", ran.stderr);
    }
    assert!(gateway.store.list_accounts(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn order_changes_which_account_answers() {
    let (upstream, gateway) = setup().await;
    let key = gateway.key("caller").await;
    add_account(&gateway, "prov", "one", "sk-one").await;
    add_account(&gateway, "prov", "two", "sk-two").await;

    proxy(&gateway, &key, "prov").await;
    ok(&gateway, &["account", "order", "prov", "two", "one"]).await;
    proxy(&gateway, &key, "prov").await;

    assert_eq!(secrets(&upstream), ["sk-one", "sk-two"]);
    let args = ["account", "order", "prov", "two"];
    let partial = run_in(gateway.home.path(), &args, b"").await;
    assert_eq!(partial.code, Some(1));
    assert!(
        partial.stderr.contains("exactly once"),
        "{}",
        partial.stderr
    );
}

#[tokio::test]
async fn account_list_shows_rest_until_as_rfc3339() {
    let (upstream, gateway) = setup().await;
    let key = gateway.key("caller").await;
    gateway.account("prov", "resting", "sk-resting").await;
    answer(&upstream, 429, "");

    assert_eq!(proxy(&gateway, &key, "prov").await, 429);
    let listed = ok(&gateway, &["account", "list"]).await;

    assert_eq!(row(&listed.stdout, "resting")[4], "2027-01-15T08:05:00Z");
}

#[tokio::test]
async fn status_shows_cooling_and_disabled_with_reason() {
    let (upstream, gateway) = setup().await;
    let empty = ok(&gateway, &["status"]).await;
    let key = gateway.key("caller").await;
    for name in ["one", "two", "three", "four"] {
        gateway.account("prov", name, "sk-marker").await;
    }
    answer(&upstream, 429, "");
    answer(&upstream, 401, "");
    answer(&upstream, 200, WITH_USAGE);

    assert_eq!(proxy(&gateway, &key, "prov").await, 200);
    ok(&gateway, &["account", "disable", "4"]).await;
    let status = ok(&gateway, &["status"]).await;

    assert_eq!(empty.stdout, "there are no accounts\n");
    let until = "2027-01-15T08:05:00Z";
    let one = [
        "1", "prov", "one", "cooling", until, "quota", "0", "0", "0", "-",
    ];
    assert_eq!(row(&status.stdout, "one"), one);
    let two = [
        "2", "prov", "two", "cooling", until, "rejected", "0", "0", "0", "-",
    ];
    assert_eq!(row(&status.stdout, "two"), two);
    let three = [
        "3", "prov", "three", "active", "-", "-", "1", "10", "0", "-",
    ];
    assert_eq!(row(&status.stdout, "three"), three);
    let four = row(&status.stdout, "four");
    assert_eq!(
        four[3..],
        [
            "disabled", "-", "disabled", "by", "operator", "0", "0", "0", "-"
        ]
    );
    assert!(!status.stdout.contains("sk-marker"));

    // Today's counts start again at midnight UTC.
    gateway.clock.advance(Duration::from_secs(16 * 3600));
    let next = ok(&gateway, &["status"]).await;
    assert_eq!(row(&next.stdout, "three")[6..], ["0", "0", "0", "-"]);
}

#[tokio::test]
async fn status_shows_how_full_an_accounts_own_limits_are() {
    let (_upstream, gateway) = setup().await;
    gateway.account("prov", "one", "sk-marker").await;
    let now = torii::clock::Clock::now(&*gateway.clock);
    let source = gateway.state.config.providers["prov"].quota_source();
    let limit = torii::quota::Limit {
        name: "week".to_string(),
        percent: 82.9,
        // Years from the day this test runs on, so a date and not a time.
        resets: Some(now + Duration::from_secs(20_000 * 86_400)),
        seen: now,
    };
    gateway
        .pool
        .note_quota(gateway.pool.taken(1), source, vec![limit]);

    let status = ok(&gateway, &["status"]).await;

    assert_eq!(
        row(&status.stdout, "one")[9..],
        ["week", "82%", "(18", "Oct)"]
    );
    assert!(status.stdout.lines().next().unwrap().ends_with("QUOTA"));
}

#[tokio::test]
async fn enable_clears_cooling_and_disabled() {
    let (upstream, gateway) = setup().await;
    let key = gateway.key("caller").await;
    gateway.account("prov", "one", "sk-one").await;
    gateway.account("prov", "two", "sk-two").await;
    answer(&upstream, 429, "");
    proxy(&gateway, &key, "prov").await;
    ok(&gateway, &["account", "disable", "2"]).await;

    ok(&gateway, &["account", "enable", "1"]).await;
    ok(&gateway, &["account", "enable", "2"]).await;
    let list = ok(&gateway, &["account", "list"]).await;
    proxy(&gateway, &key, "prov").await;

    for name in ["one", "two"] {
        assert_eq!(row(&list.stdout, name)[3], "active");
    }
    assert_eq!(secrets(&upstream).last().unwrap(), "sk-one");
    let missing = run_in(gateway.home.path(), &["account", "enable", "99"], b"").await;
    assert!(
        missing.stderr.contains("no such account"),
        "{}",
        missing.stderr
    );
}

#[tokio::test]
async fn usage_groups_and_since() {
    let (upstream, gateway) = setup().await;
    let empty = ok(&gateway, &["usage"]).await;
    gateway.account("prov", "one", "sk-marker").await;
    gateway.account("other", "one", "sk-marker").await;
    let alpha = gateway.key("alpha").await;
    let beta = gateway.key("beta").await;
    for _ in 0..3 {
        answer(&upstream, 200, WITH_USAGE);
    }
    proxy(&gateway, &alpha, "prov").await;
    proxy(&gateway, &alpha, "prov").await;
    proxy(&gateway, &beta, "other").await;

    let by_key = ok(&gateway, &["usage", "--by", "key"]).await;
    let by_provider = ok(&gateway, &["usage", "--by", "provider"]).await;

    assert_eq!(empty.stdout, "there is no usage in that time\n");
    assert_eq!(
        row(&by_key.stdout, "alpha"),
        ["alpha", "2", "20", "20.0000", "0"]
    );
    assert_eq!(
        row(&by_key.stdout, "beta"),
        ["beta", "1", "10", "no", "price", "set", "0"]
    );
    assert_eq!(
        row(&by_provider.stdout, "prov"),
        ["prov", "2", "20", "20.0000", "0"]
    );
    assert_eq!(row(&by_provider.stdout, "other")[1..3], ["1", "10"]);
    for by in ["account", "model", "tag"] {
        ok(&gateway, &["usage", "--by", by]).await;
    }

    gateway.clock.advance(Duration::from_secs(25 * 3600));
    let day = ok(&gateway, &["usage"]).await;
    let two = ok(&gateway, &["usage", "--since", "2d"]).await;
    let hours = ok(&gateway, &["usage", "--since", "26h"]).await;
    assert_eq!(day.stdout, "there is no usage in that time\n");
    assert_eq!(row(&two.stdout, "alpha")[1], "2");
    assert_eq!(row(&hours.stdout, "alpha")[1], "2");

    for bad in ["0h", "3661d", "7w", "d", "-1d", "+1d", "1.5h", ""] {
        let arg = format!("--since={bad}");
        let ran = run_in(gateway.home.path(), &["usage", &arg], b"").await;
        assert_eq!(ran.code, Some(1), "{bad}");
        assert!(ran.stderr.contains("--since"), "{}", ran.stderr);
    }
    ok(&gateway, &["usage", "--since", "3660d"]).await;
}

#[tokio::test]
async fn the_usage_command_shows_no_price_set() {
    let (upstream, gateway) = setup().await;
    gateway.account("other", "one", "sk-marker").await;
    let key = gateway.key("caller").await;
    answer(&upstream, 200, WITH_USAGE);
    proxy(&gateway, &key, "other").await;

    let usage = ok(&gateway, &["usage"]).await;

    assert!(
        usage.stdout.contains("  no price set  "),
        "{}",
        usage.stdout
    );
    assert!(!usage.stdout.contains("0.0000"), "{}", usage.stdout);
}

#[tokio::test]
async fn key_limit_set_and_clear_takes_effect_without_restart() {
    let (_upstream, gateway) = setup().await;
    gateway.account("prov", "one", "sk-marker").await;
    let args = ["key", "create", "a", "--limit", "day:requests=1"];
    let created = ok(&gateway, &args).await;
    let key = created.stdout.trim_end();
    assert_eq!(proxy(&gateway, key, "prov").await, 200);
    assert_eq!(proxy(&gateway, key, "prov").await, 429);
    let list = ok(&gateway, &["key", "list"]).await;
    assert!(list.stdout.contains("day:requests=1"), "{}", list.stdout);

    ok(&gateway, &["key", "limit", "1"]).await;
    assert_eq!(proxy(&gateway, key, "prov").await, 200);

    let rules = ["key", "limit", "1", "day:requests=2", "week:tokens=100"];
    ok(&gateway, &rules).await;
    assert_eq!(proxy(&gateway, key, "prov").await, 429);

    for bad in [
        &["day:requests=0"][..],
        &["day:requests=1", "day:requests=2"],
    ] {
        let args = [&["key", "limit", "1"][..], bad].concat();
        let ran = run_in(gateway.home.path(), &args, b"").await;
        assert_eq!(ran.code, Some(1), "{bad:?}");
    }
    assert_eq!(gateway.store.key_limits(1).await.unwrap().len(), 2);
    let args = ["key", "create", "b", "--limit", "nonsense"];
    assert_eq!(run_in(gateway.home.path(), &args, b"").await.code, Some(1));
    assert_eq!(gateway.store.list_keys().await.unwrap().len(), 1);
}

#[tokio::test]
async fn limits_that_can_under_count_are_warned_about() {
    let (_upstream, gateway) = setup().await;
    let under = "warning: a token or cost limit can under-count when a provider reports \
                 no usage; add a requests limit";
    let unpriced = "warning: provider other has no prices configured, so its usage will \
                    not count toward a cost limit, except for replies that say what was billed";

    let all = ok(&gateway, &["key", "create", "a", "--limit", "day:cost=1"]).await;
    let args = [
        "key",
        "create",
        "b",
        "--providers",
        "prov",
        "--limit",
        "day:tokens=1",
    ];
    let tokens = ok(&gateway, &args).await;
    let set = ok(
        &gateway,
        &["key", "limit", "2", "day:cost=1", "day:requests=1"],
    )
    .await;
    let both = ok(
        &gateway,
        &["key", "limit", "1", "day:cost=1", "day:requests=1"],
    )
    .await;

    assert!(all.stderr.contains(under), "{}", all.stderr);
    assert_eq!(all.stderr.matches(unpriced).count(), 1, "{}", all.stderr);
    assert!(!all.stderr.contains("provider prov "), "{}", all.stderr);
    assert!(all.stdout.starts_with("torii_") && all.stdout.lines().count() == 1);
    assert!(tokens.stderr.contains(under) && !tokens.stderr.contains("prices"));
    assert!(!set.stderr.contains("warning"), "{}", set.stderr);
    assert!(both.stderr.contains(unpriced) && !both.stderr.contains(under));
}

#[tokio::test]
async fn key_list_prints_limits_as_key_limit_takes_them() {
    let (_upstream, gateway) = setup().await;
    ok(&gateway, &["key", "create", "a"]).await;
    let rules = ["day:requests=1", "week:tokens=100", "month:cost=2.5"];
    ok(&gateway, &[&["key", "limit", "1"][..], &rules].concat()).await;
    let stored = gateway.store.key_limits(1).await.unwrap();

    let list = ok(&gateway, &["key", "list"]).await;
    // After them come the project, the setting, the cap, the expiry
    // and the last use.
    let cells = row(&list.stdout, "a");
    let printed = cells[4..cells.len() - 5].to_vec();
    ok(&gateway, &["key", "limit", "1"]).await;
    let mut args = vec!["key", "limit", "1"];
    args.extend(printed.iter().map(String::as_str));
    ok(&gateway, &args).await;

    assert_eq!(printed, rules);
    assert_eq!(gateway.store.key_limits(1).await.unwrap(), stored);
}
