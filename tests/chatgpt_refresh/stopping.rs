//! A `torii serve` process that is stopped while a refresh is under way.

use std::process::Child;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use torii::chatgpt::tokens::ChatGptTokens;
use torii::secret::MasterKey;

use super::common::{ANY_PORT, FakeUpstream, Served, TestDb, torii_serve};
use super::{PATH, client, jwt, renewed, until_seen};

const OLD_REFRESH: &str = "r-old-zq81";
const NEW_REFRESH: &str = "r-new-zq82";

struct Process {
    issuer: FakeUpstream,
    served: Served,
    db: TestDb,
    master: MasterKey,
    key: String,
    _home: tempfile::TempDir,
}

/// Serves from a home whose account `one` holds tokens that have expired.
async fn start() -> Process {
    let issuer = FakeUpstream::start().await;
    let upstream = FakeUpstream::start().await;
    let home = tempfile::TempDir::new().unwrap();
    let config = format!(
        "{ANY_PORT}\n[stop]\nwait_secs = 3\nfinish_secs = 1\n[chatgpt]\nclient_id = \"test-client\"\n\
         issuer = \"http://{}\"\n[providers.codex]\nbase_url = \"http://{}\"\n\
         auth = \"chatgpt\"\n",
        issuer.addr, upstream.addr
    );
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let master = MasterKey::load_or_create(&home.path().join("master.key")).unwrap();
    let db = TestDb::new(home.path()).await;
    let store = db.store().await;
    let check = master.seal(b"torii master key check");
    let check = store.keep_master_check(&check).await.unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let tokens = ChatGptTokens {
        access_token: jwt("old"),
        refresh_token: OLD_REFRESH.to_string(),
        account_id: "acct-1".to_string(),
        expires_at: now - 60,
        obtained_at: now - 3660,
    };
    let sealed = master.seal(&tokens.to_json());
    store
        .sign_in_account("codex", "one", &sealed, Some(&check))
        .await
        .unwrap();
    let key = store.create_key("caller", None).await.unwrap().1;
    let mut command = torii_serve(home.path());
    command.envs(db.envs());
    let served = Served::start(&mut command);
    Process {
        issuer,
        served,
        db,
        master,
        key,
        _home: home,
    }
}

impl Process {
    /// Sends a request, waits until it has made the issuer be asked, and
    /// leaves.
    async fn leave_during_the_refresh(&self) {
        let url = format!("http://{}{PATH}", self.served.address);
        let request = client().post(url).bearer_auth(&self.key).body("{}");
        let sent = tokio::spawn(async move { request.send().await });
        until_seen(&self.issuer, 1).await;
        sent.abort();
    }

    async fn stored(&self) -> ChatGptTokens {
        let store = self.db.store().await;
        let id = store.list_accounts(None).await.unwrap()[0].id;
        let sealed = store.account_secret(id).await.unwrap();
        ChatGptTokens::from_json(&self.master.open(&sealed).unwrap()).unwrap()
    }
}

fn terminate(child: &Child) {
    let id = child.id().to_string();
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &id])
        .status()
        .unwrap();
    assert!(sent.success());
}

/// Waits for `child` to end, or returns `None` at the deadline.
async fn exit_code(child: &mut Child, within: Duration) -> Option<Option<i32>> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status.code());
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_stop_waits_for_a_refresh_that_asked_and_logs_no_token() {
    let mut p = start().await;
    let new = jwt("new");
    let reply = renewed(&new, NEW_REFRESH);
    p.issuer.enqueue_stalled(reply, Duration::from_secs(3));
    p.leave_during_the_refresh().await;

    terminate(&p.served.child);
    let code = exit_code(&mut p.served.child, Duration::from_secs(30)).await;
    let log = p.served.stop();

    // AC-10
    assert_eq!(code, Some(Some(0)), "{log}");
    let tokens = p.stored().await;
    assert_eq!(tokens.access_token, new);
    assert_eq!(tokens.refresh_token, NEW_REFRESH);
    // AC-15
    assert!(log.contains("refreshed the sign-in"), "{log}");
    for secret in [jwt("old").as_str(), &new, OLD_REFRESH, NEW_REFRESH] {
        assert!(!log.contains(secret), "{log}");
    }
}

#[tokio::test]
async fn a_stop_does_not_wait_long_for_an_issuer_that_never_answers() {
    let mut p = start().await;
    let _held = p.issuer.enqueue_held(renewed(&jwt("new"), NEW_REFRESH));
    p.leave_during_the_refresh().await;

    terminate(&p.served.child);
    let code = exit_code(&mut p.served.child, Duration::from_secs(9)).await;
    let log = p.served.stop();

    // AC-11
    assert_eq!(code, Some(Some(0)), "{log}");
    assert_eq!(p.stored().await.refresh_token, OLD_REFRESH);
}

#[tokio::test]
async fn a_request_that_has_not_asked_the_issuer_cannot_start_a_refresh_while_leaving() {
    let mut p = start().await;
    p.issuer.enqueue(renewed(&jwt("new"), NEW_REFRESH));
    terminate(&p.served.child);
    let base = format!("http://{}", p.served.address);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let ready = client().get(format!("{base}/readyz")).send().await.unwrap();
        if ready.status() == 503 {
            break;
        }
        assert!(Instant::now() < deadline, "never entered leaving phase");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let response = client()
        .post(format!("{base}{PATH}"))
        .bearer_auth(&p.key)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    assert!(
        p.issuer.seen().is_empty(),
        "asked the issuer after shutdown"
    );
    assert_eq!(
        exit_code(&mut p.served.child, Duration::from_secs(10)).await,
        Some(Some(0))
    );
}
