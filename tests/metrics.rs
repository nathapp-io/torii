//! `/metrics`: what a collector reads, and that it has a port of its own.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use common::{ANY_PORT, Canned, FakeUpstream, Served, TestDb, TestGateway, give_key, torii_serve};

async fn setup(more: &str) -> (FakeUpstream, TestGateway, String) {
    let upstream = FakeUpstream::start().await;
    let address = upstream.addr;
    let toml = format!("[providers.prov]\nbase_url = \"http://{address}\"\n{more}");
    let gateway = TestGateway::start(&toml).await;
    gateway.account("prov", "private-one", "sk-marker").await;
    gateway.account("prov", "private-two", "sk-marker").await;
    let key = gateway.key("private-label").await;
    (upstream, gateway, key)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn post(gateway: &TestGateway, key: &str, path: &str) -> u16 {
    let request = client().post(gateway.url(path)).header("x-api-key", key);
    let body = "{\"model\":\"private-model\"}";
    let reply = request
        .header("x-torii-tag", "private-tag")
        .body(body)
        .send();
    let reply = reply.await.unwrap();
    let status = reply.status().as_u16();
    // To its end, so that the request is counted.
    let _ = reply.bytes().await;
    status
}

/// The samples by name and labels. Every line must be one the format allows.
fn samples(text: &str) -> BTreeMap<String, f64> {
    let mut found = BTreeMap::new();
    let mut typed = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# TYPE ") {
            let (name, kind) = rest.split_once(' ').unwrap();
            assert!(["counter", "gauge", "histogram"].contains(&kind), "{line}");
            typed.push(name.to_string());
            continue;
        }
        if line.starts_with("# HELP ") {
            continue;
        }
        let (name, value) = line.rsplit_once(' ').unwrap();
        let family = name.split('{').next().unwrap();
        let of = |one: &String| {
            family == one
                || ["_bucket", "_sum", "_count"]
                    .map(|end| format!("{one}{end}"))
                    .contains(&family.to_string())
        };
        assert!(typed.iter().any(of), "no type for {line}");
        let new = found.insert(name.to_string(), value.parse().unwrap());
        assert!(new.is_none(), "twice: {name}");
    }
    found
}

fn read(gateway: &TestGateway) -> BTreeMap<String, f64> {
    samples(&torii::metrics::text(&gateway.state))
}

/// Until `name` has `value`: a request is counted when its reply has ended.
async fn until(gateway: &TestGateway, name: &str, value: f64) -> BTreeMap<String, f64> {
    let wait = async {
        loop {
            let found = read(gateway);
            if found.get(name) == Some(&value) {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(30), wait).await;
    waited.unwrap_or_else(|_| panic!("{name} is not {value}: {:#?}", read(gateway)))
}

#[tokio::test]
async fn requests_attempts_and_refusals_are_counted() {
    let (upstream, gateway, key) = setup("").await;
    upstream.enqueue(Canned::new(429, &[("retry-after", "60")], vec![]));
    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 200);
    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 200);
    assert_eq!(
        post(&gateway, "torii_wrong", "/p/prov/v1/messages").await,
        401
    );
    assert_eq!(post(&gateway, &key, "/p/absent/v1/messages").await, 404);

    let ok = "torii_requests_total{provider=\"prov\",status=\"2xx\"}";
    let found = until(&gateway, ok, 2.0).await;

    for (name, value) in [
        (
            "torii_requests_total{provider=\"prov\",status=\"4xx\"}",
            1.0,
        ),
        // The caller chose the name, so it is not repeated.
        ("torii_requests_total{provider=\"\",status=\"4xx\"}", 1.0),
        (
            "torii_attempts_total{provider=\"prov\",account_id=\"1\",came=\"quota\"}",
            1.0,
        ),
        (
            "torii_attempts_total{provider=\"prov\",account_id=\"2\",came=\"ok\"}",
            2.0,
        ),
        (
            "torii_reply_start_seconds_count{provider=\"prov\",account_id=\"2\"}",
            2.0,
        ),
        (
            "torii_reply_start_seconds_bucket{provider=\"prov\",account_id=\"2\",le=\"+Inf\"}",
            2.0,
        ),
        (
            "torii_account_resting{provider=\"prov\",account_id=\"1\"}",
            1.0,
        ),
        (
            "torii_account_resting{provider=\"prov\",account_id=\"2\"}",
            0.0,
        ),
        ("torii_refusals_total{reason=\"unknown_key\"}", 1.0),
        ("torii_refusals_total{reason=\"invalid\"}", 1.0),
        ("torii_refusals_total{reason=\"limit\"}", 0.0),
        ("torii_requests_under_way", 0.0),
        ("torii_body_memory_bytes", 0.0),
    ] {
        assert_eq!(found.get(name), Some(&value), "{name}: {found:#?}");
    }
}

#[tokio::test]
async fn a_request_under_way_is_seen() {
    let (upstream, gateway, key) = setup("").await;
    let release = upstream.enqueue_held(Canned::new(200, &[], vec![]));
    let url = gateway.url("/p/prov/v1/messages");
    let sent = tokio::spawn(
        client()
            .post(url)
            .header("x-api-key", &key)
            .body("{}")
            .send(),
    );

    until(&gateway, "torii_requests_under_way", 1.0).await;

    release.send(()).unwrap();
    sent.await.unwrap().unwrap().bytes().await.unwrap();
    until(&gateway, "torii_requests_under_way", 0.0).await;
}

/// A caller that left is no error of the provider's.
#[tokio::test]
async fn a_caller_that_left_has_a_class_of_its_own() {
    let (upstream, gateway, key) = setup("").await;
    upstream.enqueue_stalled(Canned::new(200, &[], vec![]), Duration::from_secs(600));
    let url = gateway.url("/p/prov/v1/messages");
    let sent = tokio::spawn(
        client()
            .post(url)
            .header("x-api-key", &key)
            .body("{}")
            .send(),
    );
    until(&gateway, "torii_requests_under_way", 1.0).await;

    sent.abort();

    let left = "torii_requests_total{provider=\"prov\",status=\"left\"}";
    until(&gateway, left, 1.0).await;
}

/// Some APIs answer that themselves, and then nobody has left.
#[tokio::test]
async fn a_provider_that_answers_499_is_no_caller_that_left() {
    let (upstream, gateway, key) = setup("").await;
    upstream.enqueue(Canned::new(499, &[], vec![]));

    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 499);

    let found = until(
        &gateway,
        "torii_requests_total{provider=\"prov\",status=\"4xx\"}",
        1.0,
    )
    .await;
    assert_eq!(
        found["torii_requests_total{provider=\"prov\",status=\"left\"}"],
        0.0
    );
}

/// Else a collector would not see the first failure as a rise.
#[tokio::test]
async fn every_provider_has_every_class_from_the_start() {
    let (_upstream, gateway, _) = setup("").await;

    let found = read(&gateway);

    for class in ["2xx", "4xx", "5xx", "left"] {
        let name = format!("torii_requests_total{{provider=\"prov\",status=\"{class}\"}}");
        assert_eq!(found.get(&name), Some(&0.0), "{name}");
    }
}

/// The steps of a histogram hold all that is at most as long.
#[tokio::test]
async fn the_steps_add_up() {
    let (_upstream, gateway, _) = setup("").await;
    for millis in [1, 100, 3000, 400_000] {
        let took = Some(Duration::from_millis(millis));
        gateway
            .state
            .attempts
            .ended("prov", 1, torii::attempts::Came::Ok, took);
    }

    let found = read(&gateway);

    let of = |le: &str| {
        let labels = format!("provider=\"prov\",account_id=\"1\",le=\"{le}\"");
        found[&format!("torii_reply_start_seconds_bucket{{{labels}}}")]
    };
    assert_eq!((of("0.128"), of("2.048"), of("4.096")), (2.0, 2.0, 3.0));
    assert_eq!((of("262.144"), of("+Inf")), (3.0, 4.0));
    let sum = found["torii_reply_start_seconds_sum{provider=\"prov\",account_id=\"1\"}"];
    assert!((sum - 403.101).abs() < 0.001, "{sum}");
}

#[tokio::test]
async fn nothing_private_is_in_it() {
    let (_upstream, gateway, key) = setup("").await;
    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 200);

    let text = torii::metrics::text(&gateway.state);

    for private in ["private", "sk-marker", "127.0.0.1", key.as_str()] {
        assert!(!text.contains(private), "{private}: {text}");
    }
}

/// A scrape in an outage still tells how the gateway is.
#[tokio::test]
async fn the_database_is_not_asked() {
    let (_upstream, gateway, key) = setup("").await;
    assert_eq!(post(&gateway, &key, "/p/prov/v1/messages").await, 200);
    let sql = "DROP TABLE accounts";
    let postgres = "DROP TABLE accounts CASCADE";
    gateway.db.execute(sql, postgres).await;

    assert!(read(&gateway).contains_key("torii_usage_rows_waiting"));
}

/// The address in the log line that says `what`.
fn logged(served: &Served, what: &str) -> Option<String> {
    let log = served.log_so_far();
    let line = log.lines().find(|line| line.contains(what))?;
    let (_, rest) = line.split_once("address=")?;
    rest.split_whitespace().next().map(str::to_string)
}

async fn serve(home: &Path, more: &str) -> (TestDb, Served) {
    std::fs::write(home.join("config.toml"), format!("{ANY_PORT}\n{more}")).unwrap();
    let db = TestDb::new(home).await;
    give_key(home);
    let served = Served::start(torii_serve(home).envs(db.envs()));
    (db, served)
}

#[tokio::test]
async fn it_has_a_port_of_its_own_and_only_that() {
    let home = tempfile::TempDir::new().unwrap();
    let (_db, served) = serve(home.path(), "[metrics]\nlisten = \"127.0.0.1:0\"\n").await;
    let address = logged(&served, "metrics open").expect("no line about it");
    let get = |address: &str, path: &str| {
        let url = format!("http://{address}{path}");
        async move { client().get(url).send().await.unwrap() }
    };

    let reply = get(&address, "/metrics").await;

    assert_eq!(reply.status(), 200);
    let kind = reply.headers()["content-type"]
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(kind, "text/plain; version=0.0.4; charset=utf-8");
    let found = samples(&reply.text().await.unwrap());
    assert!(
        found
            .keys()
            .any(|name| name.starts_with("torii_build_info{"))
    );
    // Neither port has what belongs to the other.
    assert_eq!(get(&served.address, "/metrics").await.status(), 404);
    for path in ["/", "/healthz", "/keys", "/p/prov/v1/models"] {
        assert_eq!(get(&address, path).await.status(), 404, "{path}");
    }
}

#[tokio::test]
async fn it_is_off_by_default() {
    let home = tempfile::TempDir::new().unwrap();
    let (_db, served) = serve(home.path(), "").await;

    assert_eq!(logged(&served, "metrics"), None);
}

/// A page of another site whose name was made to lead to this machine.
#[tokio::test]
async fn on_loopback_a_foreign_host_is_refused() {
    let home = tempfile::TempDir::new().unwrap();
    let (_db, served) = serve(home.path(), "[metrics]\nlisten = \"127.0.0.1:0\"\n").await;
    let address = logged(&served, "metrics open").expect("no line about it");
    let url = format!("http://{address}/metrics");

    for (host, status) in [("attacker.example", 403), ("localhost:8062", 200)] {
        let request = client().get(&url).header("host", host);
        assert_eq!(request.send().await.unwrap().status(), status, "{host}");
    }
}

/// As with the web UI: callers are more important.
#[tokio::test]
async fn a_port_that_is_taken_does_not_stop_the_gateway() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let (_db, served) = serve(home.path(), &format!("[metrics]\nlisten = \"{address}\"\n")).await;

    let url = format!("http://{}/healthz", served.address);

    assert_eq!(client().get(url).send().await.unwrap().status(), 200);
    assert!(served.log_so_far().contains("cannot open the metrics"));
}

#[tokio::test]
async fn a_reload_that_would_change_it_is_refused() {
    let home = tempfile::TempDir::new().unwrap();
    let (_db, _served) = serve(home.path(), "").await;
    let more = format!("{ANY_PORT}\n[metrics]\nlisten = \"127.0.0.1:0\"\n");
    std::fs::write(home.path().join("config.toml"), more).unwrap();

    let ran = common::torii(home.path()).arg("reload").output().unwrap();

    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(!ran.status.success());
    assert!(
        said.contains("`metrics` was changed, which needs a restart"),
        "{said}"
    );
}
