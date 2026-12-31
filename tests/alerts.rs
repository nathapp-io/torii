//! What the operator is told, and when.

mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::{ANY_PORT, FakeUpstream, Served, TestDb, TestGateway, give_key, torii, torii_serve};
use serde_json::Value;
use torii::alerts::Alerting;
use torii::clock::Clock;
use torii::limits::parse_rule;
use torii::pool::Outcome;
use torii::refusals::Reason;
use torii::store::{KeyChange, LedgerRow};
use torii::usage::Usage;
use torii::wire::Wire;

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(86_400);

/// A gateway whose alerts go to a file, a line each.
struct Told {
    gateway: TestGateway,
    alerting: Alerting,
    file: PathBuf,
    read: usize,
    _dir: tempfile::TempDir,
}

impl Told {
    async fn new() -> Told {
        Told::by("cat >> \"$0\"; echo >> \"$0\"", "").await
    }

    /// `line` is run by a shell, with the file as `$0`.
    async fn by(line: &str, more: &str) -> Told {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("told");
        let command = serde_json::to_string(&["/bin/sh", "-c", line, file.to_str().unwrap()]);
        let toml = format!(
            "[alerts]\ncommand = {}\n{more}\n[providers.prov]\nbase_url = \"http://127.0.0.1:1\"\n\
             [providers.spare]\nbase_url = \"http://127.0.0.1:1\"\n",
            command.unwrap()
        );
        Told {
            gateway: TestGateway::start(&toml).await,
            alerting: Alerting::default(),
            file,
            read: 0,
            _dir: dir,
        }
    }

    /// What is told now that was not before.
    async fn now(&mut self) -> Vec<Value> {
        self.alerting.look(&self.gateway.state).await;
        let text = std::fs::read_to_string(&self.file).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let new = lines[self.read..].iter();
        let new = new
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        self.read = lines.len();
        new
    }

    async fn texts(&mut self) -> Vec<String> {
        let told = self.now().await;
        told.iter()
            .map(|alert| alert["text"].as_str().unwrap().to_string())
            .collect()
    }

    /// `texts` of each of the next minutes, together.
    async fn over(&mut self, minutes: u32) -> Vec<String> {
        let mut all = Vec::new();
        for _ in 0..minutes {
            self.gateway.clock.advance(MINUTE);
            all.extend(self.texts().await);
        }
        all
    }

    /// Has the account rest for `rest`.
    fn rest(&self, id: i64, rest: Duration) {
        let quota = Outcome::Quota {
            retry_after: Some(rest),
        };
        let pool = &self.gateway.pool;
        pool.report(pool.taken(id), &quota).unwrap();
    }

    fn serve(&self, id: i64) {
        let pool = &self.gateway.pool;
        pool.report(pool.taken(id), &Outcome::Ok).unwrap();
    }

    async fn key(&self, project: &str, label: &str, limits: &[&str]) -> i64 {
        let rules: Vec<_> = limits
            .iter()
            .map(|rule| parse_rule(rule).unwrap())
            .collect();
        let store = &self.gateway.store;
        let made = store.create_key_in(project, label, None, &rules).await;
        made.unwrap().0.id
    }

    async fn use_key(&self, key_id: i64, times: u32) {
        for _ in 0..times {
            self.gateway.store.record(self.row(key_id));
        }
        assert!(self.gateway.store.flush(MINUTE).await);
    }

    fn row(&self, key_id: i64) -> LedgerRow {
        LedgerRow {
            at: self.gateway.clock.now(),
            key_id,
            project_id: 1,
            tag: None,
            provider: "prov".to_string(),
            account_id: None,
            wire: Wire::AnthropicMessages,
            model: None,
            status: 200,
            latency_ms: 5,
            completed: true,
            usage: Usage::default(),
            cost_usd: None,
            billable: false,
        }
    }
}

#[tokio::test]
async fn a_provider_without_a_ready_account_is_told_after_two_minutes() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "sk-marker").await;
    assert!(told.texts().await.is_empty());
    told.rest(1, HOUR);
    assert!(told.texts().await.is_empty());
    assert!(told.over(1).await.is_empty());

    told.gateway.clock.advance(MINUTE);
    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    let alert = &first[0];
    assert_eq!(alert["event"], "provider_not_ready");
    assert_eq!(alert["provider"], "prov");
    assert_eq!(alert["time"], "2027-01-15T08:02:00Z");
    let text = "Provider prov has no ready account, so its requests may fail. Account main: \
                Resting until 09:00 UTC, out of quota.";
    assert_eq!(alert["text"], text);
    assert!(!alert.to_string().contains("sk-marker"));
    // The account alone is no news beside its provider.
    assert!(told.over(20).await.is_empty());

    // The rest runs out, which proves nothing.
    assert!(told.over(60).await.is_empty());
    told.serve(1);
    assert_eq!(told.texts().await, ["Provider prov works again."]);
    assert!(told.over(5).await.is_empty());
}

#[tokio::test]
async fn an_account_beside_a_ready_one_is_told_when_it_rests_for_long() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "one", "sk-one").await;
    told.gateway.account("prov", "two", "sk-two").await;
    told.rest(1, 5 * MINUTE);
    assert!(told.over(9).await.is_empty());
    told.serve(1);
    assert!(told.texts().await.is_empty());

    told.rest(1, HOUR);
    let said = told.over(12).await;

    let text = "Account one of prov is out of use. Resting until 09:09 UTC, out of quota.";
    assert_eq!(said, [text]);
    told.serve(1);
    assert_eq!(told.texts().await, ["Account one of prov works again."]);
}

#[tokio::test]
async fn an_account_that_torii_disabled_is_told_at_once_and_one_of_the_operator_never() {
    let mut told = Told::new().await;
    for name in ["ended", "wanted-off"] {
        told.gateway.account("prov", name, "secret").await;
    }
    told.gateway.account("spare", "only", "secret").await;
    let store = told.gateway.store.clone();
    for (id, reason) in [
        (1, "the sign-in has ended; run `torii account login`"),
        (2, "disabled by operator"),
        (3, "disabled by operator"),
    ] {
        let set = store.set_account_enabled(id, false, Some(reason)).await;
        assert!(set.unwrap());
    }

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "account_not_ready");
    assert_eq!(first[0]["account"], "ended");
    let text = "Account ended of prov is out of use. Disabled: the sign-in has ended; run `torii \
                account login`.";
    assert_eq!(first[0]["text"], text);
    // Its provider has no other that is wanted, which this has said.
    assert!(told.over(20).await.is_empty());
    store.set_account_enabled(1, true, None).await.unwrap();
    told.gateway.pool.clear(1);
    assert_eq!(told.texts().await, ["Account ended of prov works again."]);
}

#[tokio::test]
async fn an_account_that_rested_is_told_again_when_it_is_disabled() {
    let mut told = Told::new().await;
    for name in ["one", "two"] {
        told.gateway.account("prov", name, "secret").await;
    }
    told.rest(1, HOUR);
    assert_eq!(told.over(12).await.len(), 1);

    let store = told.gateway.store.clone();
    let ended = store.set_account_enabled(1, false, Some("the sign-in has ended"));
    ended.await.unwrap();

    let text = "Account one of prov is out of use. Disabled: the sign-in has ended.";
    assert_eq!(told.over(3).await, [text]);
}

/// A rest after an error is short, so with few requests there is hardly ever
/// one to see; and a key that is refused has no rest at all.
#[tokio::test]
async fn a_provider_that_fails_every_request_is_told_however_few_there_are() {
    for outcome in [Outcome::Transient, Outcome::AuthRejected] {
        let mut told = Told::new().await;
        told.gateway.account("prov", "main", "secret").await;
        let pool = told.gateway.pool.clone();
        let fail = || pool.report(pool.taken(1), &outcome).unwrap();
        fail();
        assert!(told.over(5).await.is_empty(), "{outcome:?}");
        fail();
        assert!(told.over(5).await.is_empty(), "{outcome:?}");
        fail();

        let said = told.over(5).await;

        assert_eq!(said.len(), 1, "{outcome:?}: {said:?}");
        let text = "Provider prov has no ready account, so its requests may fail. Account main: ";
        assert!(said[0].starts_with(text), "{said:?}");
        assert!(told.over(30).await.is_empty(), "{outcome:?}");
        told.serve(1);
        assert_eq!(told.texts().await, ["Provider prov works again."]);
    }
}

#[tokio::test]
async fn failures_with_a_success_or_hours_between_are_not_told() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "secret").await;
    let pool = told.gateway.pool.clone();
    for _ in 0..4 {
        for _ in 0..2 {
            pool.report(pool.taken(1), &Outcome::Transient).unwrap();
            assert!(told.over(4).await.is_empty());
        }
        told.serve(1);
    }
    for _ in 0..4 {
        pool.report(pool.taken(1), &Outcome::AuthRejected).unwrap();
        assert!(told.over(61).await.is_empty());
    }
    // A burst of one moment says little.
    for _ in 0..9 {
        pool.report(pool.taken(1), &Outcome::AuthRejected).unwrap();
    }
    assert!(told.over(10).await.is_empty());
}

#[tokio::test]
async fn an_account_that_fails_beside_a_good_one_is_told() {
    let mut told = Told::new().await;
    for name in ["one", "two"] {
        told.gateway.account("prov", name, "secret").await;
    }
    let pool = told.gateway.pool.clone();
    let mut said = Vec::new();
    for _ in 0..4 {
        pool.report(pool.taken(1), &Outcome::AuthRejected).unwrap();
        said.extend(told.over(4).await);
    }

    let text = "Account one of prov is out of use. Its last 4 requests failed.";
    assert_eq!(said, [text]);
}

#[tokio::test]
async fn limits_that_cannot_be_read_are_told() {
    let mut told = Told::new().await;
    told.key("default", "voice", &[]).await;
    let broken = "UPDATE gateway_keys SET limits = 'broken'";
    told.gateway.db.execute(broken, broken).await;

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "limits_unreadable");
    let text = "Key voice in default fails every request, as its limits cannot be read.";
    assert_eq!(first[0]["text"], text);
    assert!(told.over(61).await.is_empty());
}

#[tokio::test]
async fn an_account_that_is_deleted_or_disabled_does_not_work_again() {
    let mut told = Told::new().await;
    for name in ["one", "two", "three"] {
        told.gateway.account("prov", name, "secret").await;
    }
    told.rest(1, HOUR);
    told.rest(2, HOUR);
    assert_eq!(told.over(12).await.len(), 2);

    let store = told.gateway.store.clone();
    store.delete_account(1).await.unwrap();
    let off = store.set_account_enabled(2, false, Some("disabled by operator"));
    off.await.unwrap();

    assert!(told.over(90).await.is_empty());
}

/// A check that was slow puts the next one off, by an hour at most.
#[tokio::test]
async fn a_limit_is_told_when_nearly_full_and_when_reached_once_a_day() {
    let mut told = Told::new().await;
    let key = told.key("default", "voice", &["day:requests=10"]).await;
    told.use_key(key, 7).await;
    assert!(told.over(61).await.is_empty());

    told.use_key(key, 1).await;
    let near = told.over(61).await;
    told.use_key(key, 2).await;
    let reached = told.over(61).await;

    assert_eq!(
        near,
        ["Key voice in default has used 80% of its limit of 10 requests a day."]
    );
    let text = "Key voice in default has reached its limit of 10 requests a day. Its requests are \
                refused until 2027-01-16 00:00 UTC.";
    assert_eq!(reached, [text]);
    assert!(told.over(60).await.is_empty());
    told.gateway.clock.advance(DAY);
    told.use_key(key, 9).await;
    let next = told.over(61).await;
    assert_eq!(next.len(), 1, "{next:?}");
    assert!(next[0].contains("has used 90%"), "{next:?}");
}

#[tokio::test]
async fn a_shared_limit_and_another_percentage_are_told_too() {
    let mut told = Told::by("cat >> \"$0\"; echo >> \"$0\"", "limit_percent = 50").await;
    let rule = parse_rule("month:tokens=1000").unwrap();
    let store = told.gateway.store.clone();
    store.create_project("site", None, &[rule]).await.unwrap();
    store
        .create_project("off", None, &[parse_rule("day:requests=1").unwrap()])
        .await
        .unwrap();
    let key = told.key("site", "web", &[]).await;
    let off = told.key("off", "old", &["day:requests=1"]).await;
    store.set_project_enabled("off", false).await.unwrap();
    told.use_key(off, 5).await;
    let mut row = told.row(key);
    row.usage.input = Some(555);
    store.record(row);
    assert!(store.flush(MINUTE).await);

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "limit_near");
    assert_eq!(first[0]["project"], "site");
    assert_eq!(first[0]["limit"], "month:tokens=1000");
    let text = "Project site has used 55% of its limit of 1,000 tokens a month.";
    assert_eq!(first[0]["text"], text);
}

#[tokio::test]
async fn a_key_stopped_by_uncounted_use_is_told() {
    let mut told = Told::new().await;
    let key = told.key("default", "voice", &["day:cost=5"]).await;
    let since = Some(told.gateway.clock.now());
    let store = told.gateway.store.clone();
    store.set_key_uncounted(key, since).await.unwrap();
    store.record(LedgerRow {
        billable: true,
        ..told.row(key)
    });
    assert!(store.flush(MINUTE).await);

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "stopped");
    let text = "Key voice in default is stopped, as a request could not be counted. Its requests \
                are refused until 2027-01-16 00:00 UTC.";
    assert_eq!(first[0]["text"], text);
}

#[tokio::test]
async fn an_expiry_is_told_a_week_before_and_when_it_comes() {
    let mut told = Told::new().await;
    let now = told.gateway.clock.now();
    for (label, at) in [("trial", now + 7 * DAY + MINUTE), ("old", now - 8 * DAY)] {
        let key = told.key("default", label, &[]).await;
        let change = KeyChange {
            expires: Some(Some(at)),
            ..KeyChange::default()
        };
        told.gateway.store.edit_key(key, change).await.unwrap();
    }
    assert!(told.texts().await.is_empty());

    let soon = told.over(3).await;
    told.gateway.clock.advance(7 * DAY);
    let ended = told.over(3).await;

    assert_eq!(soon, ["Key trial in default expires 2027-01-22 08:01 UTC."]);
    let text = "Key trial in default expired 08:01 UTC. Its requests are refused.";
    assert_eq!(ended, [text]);
}

#[tokio::test]
async fn many_unknown_keys_are_told_once() {
    let mut told = Told::new().await;
    let refusals = told.gateway.state.refusals.clone();
    let now = told.gateway.clock.now();
    for _ in 0..19 {
        refusals.note(now, None, Reason::UnknownKey);
    }
    assert!(told.texts().await.is_empty());
    refusals.note(now, None, Reason::UnknownKey);

    let first = told.now().await;

    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["event"], "unknown_keys");
    let text = "20 requests came with a key that torii does not know since 08:00 UTC.";
    assert_eq!(first[0]["text"], text);
    refusals.note(now, None, Reason::UnknownKey);
    assert!(told.over(3).await.is_empty());
}

/// The rest is told all the same.
#[tokio::test]
async fn what_cannot_be_read_holds_nothing_else_up() {
    let mut told = Told::new().await;
    told.gateway.account("prov", "main", "secret").await;
    told.key("default", "voice", &["day:requests=10"]).await;
    let drop = "DROP TABLE ledger";
    told.gateway.db.execute(drop, drop).await;
    told.rest(1, HOUR);

    let said = told.over(4).await;

    assert_eq!(said.len(), 1, "{said:?}");
}

#[tokio::test]
async fn a_command_that_fails_is_tried_once_more() {
    // Fails the first time, and always for the second alert.
    let line =
        "t=$(cat); [ -e \"$0.once\" ] || { touch \"$0.once\"; exit 1; }; echo \"$t\" >> \"$0\"";
    let mut told = Told::by(line, "").await;
    told.gateway.account("prov", "main", "secret").await;
    told.rest(1, HOUR);
    // Seen now, and told after two minutes.
    assert!(told.texts().await.is_empty());
    assert!(told.over(2).await.is_empty());

    assert_eq!(told.over(1).await.len(), 1);
    assert!(told.over(3).await.is_empty());

    let mut never = Told::by("cat >/dev/null; echo x >> \"$0.tries\"; exit 1", "").await;
    never.gateway.account("prov", "main", "secret").await;
    never.rest(1, HOUR);
    never.over(10).await;
    let tries = std::fs::read_to_string(never.file.with_extension("tries")).unwrap();
    assert_eq!(tries.lines().count(), 2);
}

#[tokio::test]
async fn no_more_than_twenty_are_told_in_an_hour() {
    let mut told = Told::new().await;
    for n in 0..26 {
        let key = told
            .key("default", &format!("k{n}"), &["day:requests=1"])
            .await;
        told.use_key(key, 1).await;
    }

    assert_eq!(told.texts().await.len(), 20);
    assert!(told.over(50).await.is_empty());

    let later = told.over(20).await;
    assert_eq!(
        later,
        ["6 more alerts were held back, as there were too many in an hour."]
    );
}

#[tokio::test]
async fn without_a_command_nothing_is_kept() {
    let upstream = FakeUpstream::start().await;
    let toml = format!(
        "[providers.prov]\nbase_url = \"http://{}\"\n",
        upstream.addr
    );
    let gateway = TestGateway::start(&toml).await;
    let mut alerting = Alerting::default();

    alerting.look(&gateway.state).await;

    // Nothing to see but that it ends; the ledger was not read for it either.
    assert!(!alerting.is_on());
}

/// A home whose torii has something to tell from its start: a key that ends
/// soon.
async fn home(line: &str) -> (tempfile::TempDir, TestDb) {
    let home = tempfile::TempDir::new().unwrap();
    give_key(home.path());
    let words = ["/bin/sh", "-c", line, home.path().to_str().unwrap()];
    let command = serde_json::to_string(&words).unwrap();
    let config = format!("{ANY_PORT}\n[alerts]\ncommand = {command}\n");
    std::fs::write(home.path().join("config.toml"), config).unwrap();
    let db = TestDb::new(home.path()).await;
    let store = db.store().await;
    let key = store.create_key("trial", None).await.unwrap().0.id;
    let change = KeyChange {
        expires: Some(Some(std::time::SystemTime::now() + DAY)),
        ..KeyChange::default()
    };
    store.edit_key(key, change).await.unwrap();
    (home, db)
}

async fn until_there(path: &std::path::Path) {
    let there = async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let there = tokio::time::timeout(Duration::from_secs(30), there).await;
    there.unwrap_or_else(|_| panic!("{} did not come", path.display()));
}

#[tokio::test]
async fn a_running_torii_tells_and_a_reload_ends_it() {
    let (home, db) = home("cat > \"$0/new\" && mv \"$0/new\" \"$0/told\"").await;
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    let file = home.path().join("told");
    until_there(&file).await;

    let told = std::fs::read_to_string(file).unwrap();
    assert!(told.contains("\"event\":\"key_expires\""), "{told}");
    std::fs::write(home.path().join("config.toml"), ANY_PORT).unwrap();
    let reload = torii(home.path()).arg("reload").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&reload.stdout),
        "settings: alerts\n"
    );
    let test = torii(home.path()).args(["alerts", "test"]).output();
    assert_eq!(test.unwrap().status.code(), Some(1));
    let log = served.stop();
    assert!(!log.contains("/bin/sh"), "{log}");
}

#[tokio::test]
async fn a_stop_does_not_wait_for_the_command_and_ends_it() {
    let line = "echo $$ > \"$0/new\"; mv \"$0/new\" \"$0/began\"; exec sleep 600";
    let (home, db) = home(line).await;
    let mut served = Served::start(torii_serve(home.path()).envs(db.envs()));
    let began = home.path().join("began");
    until_there(&began).await;
    let command: i32 = std::fs::read_to_string(began)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let pid = i32::try_from(served.child.id()).unwrap();
    // SAFETY: a signal to a child that has not been waited for.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let ended = tokio::task::spawn_blocking(move || served.child.wait().unwrap());
    // Of its own it would be ended after ten seconds.
    let ended = tokio::time::timeout(Duration::from_secs(8), ended).await;
    assert!(ended.expect("it waited").unwrap().success());

    let gone = async {
        // SAFETY: signal 0 only asks whether the process is there.
        while unsafe { libc::kill(command, 0) } == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let gone = tokio::time::timeout(MINUTE, gone).await;
    gone.expect("the command still runs");
}
