//! What is said to a request that fits no page.

use crate::common::ui::*;

const METHODS: [&str; 8] = [
    "GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS", "TRACE", "BREW",
];

/// `method` sent from this port's own page.
async fn send(ui: &Ui, method: &str, target: &str, cookie: Option<&str>) -> Reply {
    let (host, origin) = (ui.host(), ui.origin());
    let mut headers = vec![("host", host.as_str()), ("origin", origin.as_str())];
    headers.extend(cookie.map(|cookie| ("cookie", cookie)));
    ui.send(method, target, &headers, "").await
}

#[tokio::test]
async fn without_a_session_nothing_under_s_tells_more_than_401() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let path = session.path.as_str();
    let targets = [
        path.to_string(),
        format!("{path}sign-out"),
        format!("{path}nothing"),
        "/s/unknown/".to_string(),
        "/s/unknown/sign-out".to_string(),
        "/s/unknown".to_string(),
        "/s/".to_string(),
    ];
    let first = ui.get(path, None).await;
    assert_eq!(first.status, 401);

    for target in &targets {
        for method in METHODS {
            let reply = send(&ui, method, target, None).await;
            assert_eq!(
                reply.without_date(),
                first.without_date(),
                "{method} {target}"
            );
        }
    }
}

#[tokio::test]
async fn a_wrong_method_is_405_for_who_is_signed_in_and_outside_s() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let cookie = Some(session.cookie.as_str());
    let path = session.path.as_str();
    let sign_out = format!("{path}sign-out");
    let nothing = format!("{path}nothing");

    for method in ["DELETE", "PUT", "BREW"] {
        for target in [path, sign_out.as_str()] {
            let reply = send(&ui, method, target, cookie).await;
            assert_eq!(reply.status, 405, "{method} {target}");
        }
        let reply = send(&ui, method, &nothing, cookie).await;
        assert_eq!(reply.status, 404, "{method}");
    }
    assert_eq!(send(&ui, "GET", &sign_out, cookie).await.status, 405);
    assert_eq!(send(&ui, "DELETE", "/login", None).await.status, 405);
    let styles = send(&ui, "POST", "/assets/app.css", None).await;
    assert_eq!(styles.status, 405);
}

const UNREADABLE: &str = "That form could not be read.";
const SENT: &str = "zz-sent-value";

fn assert_unreadable(reply: &Reply, what: &str) {
    assert_eq!(reply.status, 400, "{what}: {}", reply.body);
    assert!(reply.body.contains(UNREADABLE), "{what}: {}", reply.body);
    assert!(!reply.body.contains(SENT), "{what}: {}", reply.body);
}

/// A POST from this port's own page, of the given content type.
async fn post_as(ui: &Ui, target: &str, cookie: &str, kind: &str, body: &str) -> Reply {
    let (host, origin) = (ui.host(), ui.origin());
    let headers = [
        ("host", host.as_str()),
        ("origin", origin.as_str()),
        ("cookie", cookie),
        ("content-type", kind),
    ];
    ui.send("POST", target, &headers, body).await
}

#[tokio::test]
async fn a_sign_in_that_cannot_be_read_is_answered_by_torii() {
    let ui = Ui::open().await;
    let code = ui.code().await;

    let kind = post_as(&ui, "/login", "", "text/plain", &format!("code={SENT}")).await;
    assert_unreadable(&kind, "content type");
    let missing = ui.post("/login", None, &format!("other={SENT}")).await;
    assert_unreadable(&missing, "missing");
    let twice = format!("code={code}&code={SENT}");
    assert_unreadable(&ui.post("/login", None, &twice).await, "doubled");
    let query = ui.get(&format!("/login?{twice}"), None).await;
    assert_unreadable(&query, "query");
    // None of that used the code.
    assert_eq!(ui.login(&code).await.status, 303);
}

#[tokio::test]
async fn a_form_of_a_session_that_cannot_be_read_is_answered_by_torii() {
    let ui = Ui::open().await;
    let session = ui.sign_in().await;
    let target = format!("{}sign-out", session.path);
    let token = ui.token(&session).await;
    let cookie = session.cookie.as_str();
    let good = format!("token={token}");

    let kinds = [
        "text/plain",
        "multipart/form-data; boundary=x",
        "application/json",
    ];
    for kind in kinds {
        let reply = post_as(&ui, &target, cookie, kind, &good).await;
        assert_unreadable(&reply, kind);
    }
    let twice = format!("{good}&token={SENT}");
    assert_unreadable(&ui.post_form(&session, &twice).await, "doubled token");

    // The token was not used by any of them.
    let kind = "application/x-www-form-urlencoded; charset=UTF-8";
    let reply = post_as(&ui, &target, cookie, kind, &good).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
}
