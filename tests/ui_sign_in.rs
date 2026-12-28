//! Signing in to the web UI with a one-time link, over a real connection.

mod common;
#[path = "ui_sign_in/ending.rs"]
mod ending;
#[path = "ui_sign_in/guard.rs"]
mod guard;
#[path = "ui_sign_in/refusals.rs"]
mod refusals;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::ui::*;
use tracing::Level;
use tracing::subscriber::NoSubscriber;

#[tokio::test]
async fn looking_at_the_link_does_not_use_it() {
    let ui = Ui::open().await;
    let code = ui.code().await;
    let link = format!("/login?code={code}");

    let first = ui.get(&link, None).await;
    let second = ui.get(&link, None).await;
    let head = ui.send("HEAD", &link, &[("host", &ui.host())], "").await;

    assert_eq!((first.status, second.status, head.status), (200, 200, 200));
    assert!(first.body.contains("Sign in</button>"), "{}", first.body);
    assert!(first.body.contains(&code), "{}", first.body);
    assert!(first.header("set-cookie").is_none());
    assert_eq!(ui.login(&code).await.status, 303);
}

#[tokio::test]
async fn the_page_does_not_say_whether_a_code_is_good() {
    let ui = Ui::open().await;
    let code = ui.code().await;

    let good = ui.get(&format!("/login?code={code}"), None).await;
    let bad = ui.get("/login?code=%22%3E%3Cb%3E", None).await;

    assert_eq!((good.status, bad.status), (200, 200));
    assert!(!bad.body.contains("<b>"), "{}", bad.body);
    let without = good.body.replace(&code, "&quot;&gt;&lt;b&gt;");
    assert_eq!(bad.body, without);
}

#[tokio::test]
async fn a_used_code_is_refused() {
    let ui = Ui::open().await;
    let code = ui.code().await;
    assert_eq!(ui.login(&code).await.status, 303);

    let used = ui.login(&code).await;
    let late = ui.code().await;
    ui.gateway.clock.advance(Duration::from_secs(120));
    let late = ui.login(&late).await;

    for reply in [used, late, ui.login("").await] {
        assert_eq!(reply.status, 401);
        assert!(reply.header("set-cookie").is_none());
        let body = &reply.body;
        assert!(body.contains("This link has been used or is too old."));
        assert!(body.contains("Run <code>torii ui</code> for a new one."));
    }
}

#[tokio::test]
async fn signing_in_sets_a_cookie_for_its_path() {
    let ui = Ui::open().await;

    let reply = ui.login(&ui.code().await).await;

    assert_eq!(reply.status, 303);
    let location = reply.header("location").unwrap();
    let cookie = reply.header("set-cookie").unwrap();
    let path = location.strip_prefix("/s/").unwrap();
    let path = path.strip_suffix('/').unwrap();
    let (pair, attributes) = cookie.split_once("; ").unwrap();
    let secret = pair.strip_prefix("torii=").unwrap();
    assert_eq!((path.len(), secret.len()), (43, 43));
    assert_ne!(path, secret);
    let expected = format!("Path={location}; HttpOnly; SameSite=Strict");
    assert_eq!(attributes, expected);
    let home = ui.get(location, Some(pair)).await;
    assert_eq!(home.status, 200);
    assert!(home.body.contains("Sign out</button>"), "{}", home.body);
    let action = format!("action=\"{location}sign-out\"");
    assert!(home.body.contains(&action), "{}", home.body);
}

#[tokio::test]
async fn no_session_answers_one_way() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let other = ui.sign_in().await;
    let ended = ui.sign_in().await;
    assert_eq!(ui.sign_out(&ended).await.status, 200);
    let wrong = format!("torii={}", "A".repeat(43));
    let (path, cookie) = (session.path.as_str(), session.cookie.as_str());
    let tries = [
        ("/", None),
        ("/nothing", Some(cookie)),
        ("/favicon.ico", None),
        ("/s/", Some(cookie)),
        ("/s/unknown/", Some(cookie)),
        (path, None),
        (path, Some(wrong.as_str())),
        (path, Some(other.cookie.as_str())),
        (path.trim_end_matches('/'), None),
        (ended.path.as_str(), Some(ended.cookie.as_str())),
    ];
    let first = ui.get("/", None).await;

    assert_eq!(first.status, 401);
    let text = "Run <code>torii ui</code> to get a sign-in link";
    assert!(first.body.contains(text), "{}", first.body);
    for (target, cookie) in tries {
        let reply = ui.get(target, cookie).await;
        assert_eq!(reply.without_date(), first.without_date(), "{target}");
    }
    let inside = format!("{path}nothing");
    assert_eq!(ui.get(&inside, Some(cookie)).await.status, 404);
    assert_eq!(ui.get(&inside, None).await.status, 401);
}

#[tokio::test]
async fn another_cookie_of_the_same_name_does_no_harm() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let cookie = &session.cookie;
    let headers = [
        format!("torii=other; {cookie}"),
        format!("{cookie}; torii=other"),
        // Another local app may set a cookie of any bytes for every path.
        format!("name=caf\u{e9}; {cookie}"),
    ];

    for header in &headers {
        let reply = ui.get(&session.path, Some(header)).await;
        assert_eq!(reply.status, 200, "{header}");
    }
    let host = ui.host();
    let two = [
        ("host", host.as_str()),
        ("cookie", "torii=other"),
        ("cookie", cookie.as_str()),
    ];
    let reply = ui.send("GET", &session.path, &two, "").await;
    assert_eq!(reply.status, 200);
}

#[tokio::test]
async fn a_form_is_taken_once() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let other = ui.sign_in().await;
    let theirs = ui.token(&other).await;
    let form_refused = "This form was already sent, or is too old.";

    for body in ["", "token=wrong", &format!("token={theirs}")] {
        let reply = ui.post_form(&session, body).await;
        assert_eq!(reply.status, 409, "{body}");
        assert!(reply.body.contains(form_refused), "{}", reply.body);
    }
    // Nothing was done, and the other session's token is still good.
    assert_eq!(
        ui.get(&session.path, Some(&session.cookie)).await.status,
        200
    );
    let body = format!("token={theirs}");
    assert_eq!(ui.post_form(&other, &body).await.status, 200);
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

#[tokio::test]
async fn nothing_secret_is_logged() {
    // Only this thread is captured; the test runtime runs everything on it.
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // test's thread could be cached as disabled; a second one prevents that.
    let _second = tracing::Dispatch::new(NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let ui = Ui::open().await;
    let code = ui.code().await;

    ui.get(&format!("/login?code={code}"), None).await;
    let session = ui.session(ui.login(&code).await);
    ui.login(&code).await;
    let token = ui.token(&session).await;
    ui.post_form(&session, "token=ZZ-WRONG-TOKEN").await;
    ui.post_form(&session, &format!("token={token}")).await;
    ui.get(&session.path, Some(&session.cookie)).await;

    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("signed in to the web UI"), "{log}");
    assert!(log.contains("signed out of the web UI"), "{log}");
    let path = session.path.trim_matches('/').trim_start_matches("s/");
    let secret = session.cookie.trim_start_matches("torii=");
    for hidden in [&code, path, secret, &token, "ZZ-WRONG-TOKEN"] {
        assert!(!log.contains(hidden), "{hidden} in:\n{log}");
    }
}
